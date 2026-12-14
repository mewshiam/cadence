export type ProviderId = 'youtube' | 'soundcloud' | 'direct' | 'radio' | 'spotify' | string;

/** Static track information (safe to send to the dashboard). */
export interface TrackMeta {
	title: string;
	artist?: string;
	/** Seconds; undefined for live streams. */
	durationSec?: number;
	thumbnailUrl?: string;
	provider: ProviderId;
	/** Provider-specific track id (e.g. YouTube video id). */
	providerTrackId?: string;
	/** The URL the user submitted. */
	originalUrl: string;
	isLive?: boolean;
	/** Original provider if this is a fallback substitution. */
	substitutedFrom?: string;
}

/** Full resolution result (internal — streamUrl is stripped before the API). */
export interface ResolvedTrack extends TrackMeta {
	/** Direct media URL that FFmpeg/Node will fetch (always via proxy when enabled). */
	streamUrl: string;
	/** Optional HTTP headers needed to fetch the stream (user-agent, referer...). */
	streamHeaders?: Record<string, string>;
	/** File extension hint for the stream. */
	streamFormat?: string;
	/** True for continuous radio streams. */
	isStream?: boolean;
	/** Where this resolution came from: original request or fallback. */
	resolutionPath: 'original' | 'fallback';
	/** Match confidence when resolutionPath === 'fallback'. */
	matchConfidence?: number;
}

export interface SearchResult extends TrackMeta {
	/** Opaque handle for "pick" (provider + id encode the track). */
	handle: string;
}

export interface QueueItem {
	id: string;
	track: TrackMeta;
	addedAt: number;
	addedBy: { name: string; uid?: string; username?: string; origin: 'ts3' | 'web' | 'system' };
	/** 1-based position is implied by array order in the queue. */
}

export interface NowPlaying {
	item: QueueItem;
	/** Position in seconds within the track. */
	positionSec: number;
	/** Duration if known. */
	durationSec?: number;
	startedAt: number;
}

export type PlaybackStatus = 'stopped' | 'playing' | 'paused' | 'connecting' | 'radio';

export interface RadioStation {
	id: number;
	name: string;
	url: string;
	homepage?: string;
	genre?: string;
	order: number;
	enabled: boolean;
}

export interface HistoryEntry {
	id: number;
	title: string;
	artist?: string;
	provider: ProviderId;
	originalUrl: string;
	thumbnailUrl?: string;
	playedAt: number;
	durationSec?: number;
	/** Null when radio. */
	listeners?: number | null;
	addedBy?: string;
}

export interface Ts3ClientInfo {
	clientId: number;
	uid: string;
	nickname: string;
	channelId: number;
	away: boolean;
	inputMuted: boolean;
	outputMuted: boolean;
	serverGroups?: number[];
}

export interface Ts3ChannelInfo {
	id: number;
	name: string;
	parentId: number;
	clientCount: number;
}

export interface ProxyStatus {
	enabled: boolean;
	protocol: string;
	/** host with credentials redacted. */
	endpointRedacted: string;
	hasAuth: boolean;
	/** 'disabled' = proxy off; otherwise last test/attempt outcome. */
	status: 'disabled' | 'unknown' | 'ok' | 'error';
	lastSuccessAt?: number;
	lastError?: string;
	lastErrorAt?: number;
	/** Cumulative counters (since process start). */
	requests: number;
	requestsFailed: number;
}

export interface BotStats {
	uptimeSec: number;
	cpuPercent: number;
	memoryMB: number;
	tracksPlayed: number;
	providerCalls: number;
	proxyRequests: number;
	sidecarRestarts: number;
}

export interface StateSnapshot {
	bot: {
		name: string;
		version: string;
		startedAt: number;
	};
	ts3: {
		connected: boolean;
		connecting: boolean;
		host: string;
		port: number;
		nickname: string;
		channel: Ts3ChannelInfo | null;
		clientId: number | null;
		listeners: Ts3ClientInfo[];
		channels: Ts3ChannelInfo[];
		serverName: string;
		error?: string;
	};
	playback: {
		status: PlaybackStatus;
		volume: number;
		repeat: 'off' | 'track' | 'queue';
		shuffle: boolean;
		now: NowPlaying | null;
		bufferedMs: number;
		radioStation?: RadioStation | null;
		radioTitle?: string;
	};
	queue: {
		items: QueueItem[];
		totalSec: number;
	};
	history: HistoryEntry[];
	proxy: ProxyStatus;
	stats: BotStats;
}

/** Realtime event frames sent over /ws after the initial snapshot. */
export type RealtimeEvent =
	| { t: 'snapshot'; data: StateSnapshot }
	| { t: 'playback'; data: StateSnapshot['playback'] }
	| { t: 'queue'; data: StateSnapshot['queue'] }
	| { t: 'ts3'; data: StateSnapshot['ts3'] }
	| { t: 'proxy'; data: ProxyStatus }
	| { t: 'stats'; data: BotStats }
	| { t: 'history'; data: HistoryEntry[] }
	| { t: 'activity'; data: { at: number; kind: string; text: string; actor?: string } };
