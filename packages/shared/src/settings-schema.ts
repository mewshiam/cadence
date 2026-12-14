import type { Permission } from './permissions.js';
import type { Settings } from './settings.js';

export type FieldType =
	| 'string'
	| 'number'
	| 'boolean'
	| 'enum'
	| 'secret'
	| 'text'
	| 'url'
	| 'json';

export interface SettingFieldDef {
	key: string;
	label: string;
	type: FieldType;
	help?: string;
	options?: string[];
	min?: number;
	max?: number;
	step?: number;
	/** Value is redacted everywhere except explicit edit endpoints. */
	secret?: boolean;
	/** Applying this field requires reconnecting the TeamSpeak connection. */
	requiresReconnect?: boolean;
	/** Permission needed to change this field (default: settings.edit). */
	permission?: Permission;
	/** Field is computed/managed elsewhere; shown read-only in the dashboard. */
	readonly?: boolean;
}

export interface SettingsSectionDef {
	id: keyof Settings;
	label: string;
	description: string;
	fields: SettingFieldDef[];
}

export const SETTINGS_SCHEMA: SettingsSectionDef[] = [
	{
		id: 'general',
		label: 'General',
		description: 'Bot name and messages.',
		fields: [
			{ key: 'nickname', label: 'Bot nickname', type: 'string', requiresReconnect: true },
			{ key: 'welcomeMessage', label: 'Welcome message', type: 'text', help: 'Sent to the channel after connecting. Empty disables it.' },
			{ key: 'statusMessage', label: 'Status message', type: 'text', help: 'Used for periodic/away status text.' },
		],
	},
	{
		id: 'teamspeak',
		label: 'TeamSpeak Connection',
		description: 'Server address and connection behavior.',
		fields: [
			{ key: 'host', label: 'Server address', type: 'string', requiresReconnect: true, help: 'Hostname or IP of the TS3 server (voice address).' },
			{ key: 'port', label: 'Voice port', type: 'number', min: 1, max: 65535, requiresReconnect: true },
			{ key: 'serverPassword', label: 'Server password', type: 'secret', requiresReconnect: true, help: 'Leave empty for public servers.' },
			{ key: 'autoReconnect', label: 'Automatic reconnection', type: 'boolean' },
			{ key: 'reconnectIntervalSec', label: 'Reconnect interval (s)', type: 'number', min: 1, max: 300 },
			{ key: 'connectTimeoutSec', label: 'Connection timeout (s)', type: 'number', min: 2, max: 300 },
			{ key: 'recoverFromKick', label: 'Recover after kick/move', type: booleanType() },
			{ key: 'awayOnIdle', label: 'Go away when idle', type: 'boolean' },
			{ key: 'idleAfterMin', label: 'Idle threshold (min)', type: 'number', min: 1, max: 1440 },
		],
	},
	{
		id: 'identity',
		label: 'Bot Identity',
		description: 'The persistent TeamSpeak identity (unique client id survives restarts).',
		fields: [
			{
				key: 'identity',
				label: 'Identity string',
				type: 'secret',
				readonly: true,
				help: 'Managed automatically. Export/import via the buttons below — never share this string.',
			},
		],
	},
	{
		id: 'channel',
		label: 'Channel',
		description: 'Which channel the bot joins and channel behavior.',
		fields: [
			{ key: 'channelPath', label: 'Channel path', type: 'string', requiresReconnect: true, help: 'e.g. "Music/Lobby". Empty = server default channel.' },
			{ key: 'channelId', label: 'Channel ID', type: 'number', min: 0, requiresReconnect: true, help: 'Overrides the path when set. 0 = unused.' },
			{ key: 'channelPassword', label: 'Channel password', type: 'secret', requiresReconnect: true },
			{ key: 'rejoinChannel', label: 'Rejoin configured channel automatically', type: 'boolean' },
			{ key: 'followUserUid', label: 'Follow user (unique id)', type: 'string', help: 'Move the bot when this user changes channels. Empty disables following.' },
		],
	},
	{
		id: 'proxy',
		label: 'Proxy',
		description: 'Proxy for ALL music/media traffic. TeamSpeak traffic never uses it.',
		fields: [
			{ key: 'enabled', label: 'Enable media proxy', type: 'boolean' },
			{ key: 'protocol', label: 'Protocol', type: 'enum', options: ['http', 'https', 'socks5', 'socks5h'], help: 'socks5h = SOCKS5 with remote DNS resolution.' },
			{ key: 'host', label: 'Proxy host', type: 'string' },
			{ key: 'port', label: 'Proxy port', type: 'number', min: 1, max: 65535 },
			{ key: 'username', label: 'Username', type: 'string', help: 'Optional (proxy auth).' },
			{ key: 'password', label: 'Password', type: 'secret', help: 'Optional (proxy auth). Redacted in all logs.' },
			{ key: 'testUrl', label: 'Connectivity test URL', type: 'url' },
			{
				key: 'sourceOverrides',
				label: 'Per-source overrides',
				type: 'json',
				help: 'Map of source id (youtube/soundcloud/ytdlp/…) to its own proxy endpoint. Empty = use the default proxy.',
			},
		],
	},
	{
		id: 'providers',
		label: 'Music Providers',
		description: 'Sources, priority and fallback behavior.',
		fields: [
			{ key: 'youtube', label: 'YouTube enabled', type: 'boolean' },
			{ key: 'soundcloud', label: 'SoundCloud enabled', type: 'boolean' },
			{ key: 'direct', label: 'Direct audio URLs enabled', type: 'boolean' },
			{ key: 'radio', label: 'Internet radio enabled', type: 'boolean' },
			{ key: 'spotifyMetadata', label: 'Spotify links (metadata search only)', type: 'boolean', help: 'Resolves Spotify links to title/artist and searches playable providers.' },
			{ key: 'priority', label: 'Provider priority', type: 'json', readonly: true, help: 'Ordered by dragging in the list below.' },
			{ key: 'resolveTimeoutSec', label: 'Resolve timeout (s)', type: 'number', min: 5, max: 300 },
			{ key: 'retries', label: 'Retries per provider', type: 'number', min: 0, max: 5 },
			{ key: 'fallbackEnabled', label: 'Alternative-source fallback', type: 'boolean' },
			{ key: 'fallbackThreshold', label: 'Auto-play match threshold', type: 'number', min: 0, max: 1, step: 0.05, help: 'Confidence needed to substitute a failed track automatically.' },
			{ key: 'fallbackOfferThreshold', label: 'Offer-alternatives threshold', type: 'number', min: 0, max: 1, step: 0.05, help: 'Below this, failures are reported without suggestions.' },
			{ key: 'circuitBreakerFailures', label: 'Circuit breaker failures', type: 'number', min: 1, max: 20, help: 'Consecutive failures before a provider is paused.' },
			{ key: 'circuitBreakerCooldownSec', label: 'Circuit breaker cooldown (s)', type: 'number', min: 10, max: 3600 },
		],
	},
	{
		id: 'audio',
		label: 'Audio',
		description: 'Encoding and playback pipeline.',
		fields: [
			{ key: 'sampleRate', label: 'Sample rate (Hz)', type: 'number', readonly: true, help: 'TeamSpeak OpusMusic is fixed at 48000 Hz.' },
			{ key: 'bitrateKbps', label: 'Opus bitrate (kbps)', type: 'number', min: 16, max: 256 },
			{ key: 'channels', label: 'Channels', type: 'enum', options: ['stereo', 'mono'] },
			{ key: 'volume', label: 'Default volume (%)', type: 'number', min: 0, max: 150 },
			{ key: 'loudnessNormalization', label: 'Loudness normalization', type: 'boolean' },
			{ key: 'loudnessTargetLUFS', label: 'Loudness target (LUFS)', type: 'number', min: -40, max: -5 },
			{ key: 'bufferMs', label: 'Playback buffer (ms)', type: 'number', min: 300, max: 5000, help: 'Sidecar jitter buffer target; smooths network hiccups.' },
			{ key: 'prefetchSec', label: 'Gapless prefetch window (s)', type: 'number', min: 0, max: 60, help: 'Start decoding the next track this many seconds before the current one ends.' },
		],
	},
	{
		id: 'queue',
		label: 'Queue',
		description: 'Limits and duplicate handling.',
		fields: [
			{ key: 'maxSize', label: 'Maximum queue size', type: 'number', min: 1, max: 2000 },
			{ key: 'perUserLimit', label: 'Pending tracks per user', type: 'number', min: 1, max: 100 },
			{ key: 'duplicates', label: 'Duplicate tracks', type: 'enum', options: ['allow', 'reject'] },
			{ key: 'historySize', label: 'History entries kept', type: 'number', min: 50, max: 5000 },
		],
	},
	{
		id: 'radio',
		label: 'Radio & Auto-DJ',
		description: 'Internet radio behavior when the queue is empty.',
		fields: [
			{ key: 'enabled', label: 'Radio feature enabled', type: 'boolean' },
			{ key: 'autoPlayWhenEmpty', label: 'Auto-play radio when queue is empty', type: 'boolean' },
			{ key: 'announceTransitions', label: 'Announce music ↔ radio transitions in chat', type: 'boolean' },
			{ key: 'reconnectAttempts', label: 'Reconnect attempts', type: 'number', min: 1, max: 20 },
			{ key: 'reconnectDelaySec', label: 'Reconnect delay (s)', type: 'number', min: 1, max: 120 },
			{ key: 'chainFallbackAfterFailures', label: 'Fallback station after N failures', type: 'number', min: 1, max: 20, help: 'Switches to the next station in the preset order.' },
		],
	},
	{
		id: 'permissions',
		label: 'Permissions',
		description: 'Defaults and vote-to-skip. User/role management lives on the Users page.',
		fields: [
			{ key: 'unknownUserRole', label: 'Role for unknown TS3 users', type: 'enum', options: ['listener', 'dj', 'moderator'] },
			{ key: 'voteSkipEnabled', label: 'Vote-to-skip enabled', type: 'boolean' },
			{ key: 'voteSkipThresholdPct', label: 'Vote-skip threshold (%)', type: 'number', min: 10, max: 100, help: 'Share of channel clients required.' },
			{ key: 'voteSkipExcludeRequester', label: 'Exclude track requester from votes', type: 'boolean' },
		],
	},
	{
		id: 'chatcommands',
		label: 'Chat Commands',
		description: 'Prefix, cooldowns, aliases and per-command roles.',
		fields: [
			{ key: 'prefix', label: 'Command prefix', type: 'string' },
			{ key: 'cooldownSec', label: 'Per-user cooldown (s)', type: 'number', min: 0, max: 60 },
			{ key: 'aliases', label: 'Aliases', type: 'json', readonly: true, help: 'Edited in the list below.' },
			{ key: 'commandPermissions', label: 'Command role overrides', type: 'json', readonly: true },
		],
	},
	{
		id: 'automation',
		label: 'Automatic Behaviors',
		description: 'Unattended operation.',
		fields: [
			{ key: 'pauseWhenAlone', label: 'Pause when nobody is listening', type: 'boolean' },
			{ key: 'resumeOnReturn', label: 'Resume when listeners return', type: 'boolean' },
			{ key: 'mode247', label: '24/7 mode (never auto-pause)', type: 'boolean' },
			{ key: 'restorePlaybackState', label: 'Restore playback state on restart', type: 'boolean' },
			{ key: 'cleanupTempFiles', label: 'Automatic temp file cleanup', type: 'boolean' },
			{ key: 'prefetchNext', label: 'Prefetch upcoming tracks', type: 'boolean' },
			{ key: 'greetingsEnabled', label: 'Greet users joining the channel', type: 'boolean' },
			{ key: 'greetingMessages', label: 'Greeting messages', type: 'json', readonly: true, help: '{name} is replaced with the joining user. One is picked randomly.' },
		],
	},
	{
		id: 'advanced',
		label: 'Advanced',
		description: 'Logging, snapshots, internal timings.',
		fields: [
			{ key: 'logLevel', label: 'Log level', type: 'enum', options: ['debug', 'info', 'warn', 'error'] },
			{ key: 'logFile', label: 'Also write log file', type: 'boolean' },
			{ key: 'snapshotIntervalSec', label: 'State snapshot interval (s)', type: 'number', min: 1, max: 60 },
			{ key: 'statsIntervalSec', label: 'Stats interval (s)', type: 'number', min: 1, max: 60 },
			{ key: 'allowPrivateNetworks', label: 'Allow media from private networks', type: 'boolean', permission: 'proxy.edit', help: 'Permits direct media URLs pointing at LAN/loopback addresses. Off by default (SSRF protection).' },
		],
	},
];

function booleanType(): 'boolean' {
	return 'boolean';
}

const SCHEMA_INDEX = new Map<string, SettingFieldDef>();
for (const section of SETTINGS_SCHEMA) {
	for (const field of section.fields) {
		SCHEMA_INDEX.set(`${section.id}.${field.key}`, field);
	}
}

export function getFieldDef(section: string, key: string): SettingFieldDef | undefined {
	return SCHEMA_INDEX.get(`${section}.${key}`);
}

/** Validate a raw value for a field. Returns an error string or null when valid. */
export function validateSettingValue(
	section: string,
	key: string,
	value: unknown,
): string | null {
	const def = getFieldDef(section, key);
	if (!def) return `Unknown setting ${section}.${key}`;
	switch (def.type) {
		case 'boolean':
			if (typeof value !== 'boolean') return 'Must be true or false.';
			break;
		case 'number': {
			if (typeof value !== 'number' || !Number.isFinite(value)) return 'Must be a number.';
			if (def.min !== undefined && value < def.min) return `Must be ≥ ${def.min}.`;
			if (def.max !== undefined && value > def.max) return `Must be ≤ ${def.max}.`;
			break;
		}
		case 'enum':
			if (typeof value !== 'string' || !def.options?.includes(value)) {
				return `Must be one of: ${def.options?.join(', ')}.`;
			}
			break;
		case 'string':
		case 'secret':
		case 'text':
			if (typeof value !== 'string') return 'Must be a string.';
			if (key === 'host' && section === 'teamspeak' && value.includes('://')) {
				return 'Enter a bare host or IP, without scheme.';
			}
			if (key === 'prefix' && section === 'chatcommands' && value.length > 3) {
				return 'Prefix must be at most 3 characters.';
			}
			break;
		case 'url':
			if (typeof value !== 'string') return 'Must be a string.';
			if (value.length > 0 && !/^https?:\/\//.test(value)) return 'Must be an http(s) URL.';
			break;
		case 'json':
			// JSON fields are validated by their dedicated endpoints
			// (reorder/aliases APIs), with structural checks here.
			if (section === 'proxy' && key === 'sourceOverrides') {
				return validateSourceOverrides(value);
			}
			return null;
	}
	return null;
}

const PROXY_PROTOCOLS = ['http', 'https', 'socks5', 'socks5h'];

function validateSourceOverrides(value: unknown): string | null {
	if (value === null || value === undefined) return null;
	if (typeof value !== 'object' || Array.isArray(value)) return 'Must be an object of source id → proxy endpoint.';
	for (const [source, override] of Object.entries(value as Record<string, unknown>)) {
		if (!/^[\w-]{1,32}$/.test(source)) return `Invalid source id: ${source}`;
		if (typeof override !== 'object' || override === null || Array.isArray(override)) {
			return `Override for ${source} must be an object.`;
		}
		const o = override as Record<string, unknown>;
		if (typeof o.enabled !== 'boolean') return `Override ${source}.enabled must be a boolean.`;
		if (!PROXY_PROTOCOLS.includes(String(o.protocol))) return `Override ${source}.protocol is invalid.`;
		if (typeof o.host !== 'string' || o.host.length === 0) return `Override ${source}.host is required.`;
		if (typeof o.port !== 'number' || o.port < 1 || o.port > 65535) return `Override ${source}.port must be 1-65535.`;
		if (o.username !== undefined && typeof o.username !== 'string') return `Override ${source}.username must be a string.`;
		if (o.password !== undefined && typeof o.password !== 'string') return `Override ${source}.password must be a string.`;
	}
	return null;
}
