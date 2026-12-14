import type { ResolvedTrack, RadioStation, QueueItem, TrackMeta } from '@cadence/shared';
import type { ConfigManager, EventBus, LibraryStore, RuntimeStore } from '@cadence/core';
import { logger } from '@cadence/core';
import type { Resolver, Resolution, AudioPipeline, AudioInput } from '@cadence/media';
import { MediaError } from '@cadence/media';
import type { QueueManager } from './queue.js';

/** The audio output (implemented by Ts3Connection; fakes in tests). */
export interface AudioSink {
	startAudio(channels: 'stereo' | 'mono'): void;
	stopAudio(): void;
	writePcm(chunk: Buffer): boolean;
	/** Register for sidecar buffer level feedback (flow control). */
	onBufferLevel(cb: (ms: number, high: boolean) => void): void;
}

export interface PlaybackDeps {
	config: ConfigManager;
	events: EventBus;
	library: LibraryStore;
	runtime: RuntimeStore;
	resolver: Resolver;
	queue: QueueManager;
	sink: AudioSink;
	/** Who is in the bot channel (for auto-pause + vote-skip). */
	getListeners: () => { uid?: string; nickname: string }[];
	/** Channel announcement (welcome/fallback/radio transitions). */
	announce: (text: string) => void;
	/** Create an audio pipeline (injected for testability). */
	createPipeline: (input: AudioInput, gain: number) => AudioPipeline;
}

type Status = 'stopped' | 'playing' | 'paused' | 'connecting' | 'radio';

interface NowPlayingState {
	item: QueueItem;
	pipeline: AudioPipeline;
	positionBaseSec: number;
	/** Fallback info for announcements. */
	fallback?: { reason: string; confidence: number; fromProvider: string };
	/** Track of original request for metadata (durations etc.). */
	seeking?: boolean;
}

interface RadioState {
	station: RadioStation;
	pipeline: AudioPipeline;
	stationFailures: number;
}

const PCM_BYTES_PER_SEC_STEREO = 48000 * 2 * 2;
const MIN_HISTORY_SEC = 30;

/** Strip resolution-only fields to get the persistable track metadata. */
export function toTrackMeta(track: ResolvedTrack): TrackMeta {
	return {
		title: track.title,
		artist: track.artist,
		durationSec: track.durationSec,
		thumbnailUrl: track.thumbnailUrl,
		provider: track.provider,
		providerTrackId: track.providerTrackId,
		originalUrl: track.originalUrl,
		isLive: track.isLive,
		substitutedFrom: track.substitutedFrom,
	};
}

/**
 * Central playback controller: queue advancement, the FFmpeg pipeline,
 * gapless prebuffering, radio/Auto-DJ, automatic behaviors, vote-skip and
 * state persistence. Both chat commands and the dashboard call the same
 * methods, so both interfaces always see identical state.
 */
export class PlaybackController {
	status: Status = 'stopped';
	volume = 80;
	repeat: 'off' | 'track' | 'queue' = 'off';
	shuffleOn = false;
	now: NowPlayingState | null = null;
	radio: RadioState | null = null;
	radioTitle = '';
	bufferedMs = 0;
	tracksPlayed = 0;

	private playedList: QueueItem[] = [];
	private userPaused = false;
	private alonePaused = false;
	private flowPaused = false;
	private votes = new Set<string>();
	private snapshotTimer: NodeJS.Timeout | null = null;
	private prefetch: { item: QueueItem; promise: Promise<ResolvedTrack | null> } | null = null;
	private stoppingRadio = false;
	private lastQueueIdle = true;
	private readonly log = logger.component('playback');

	constructor(private deps: PlaybackDeps) {
		this.volume = deps.config.get().audio.volume;
		deps.sink.onBufferLevel((ms, high) => this.onBufferLevel(ms, high));
		// Auto-pause when alone.
		deps.events.on('ts3:clients', () => this.checkAutoPause());
		// Queue changes: start playback when the first track arrives, or
		// start the radio when the queue empties out.
		deps.events.on('queue:changed', (data) => {
			const items = Array.isArray((data as { items?: unknown[] } | null)?.items)
				? ((data as { items: QueueItem[] }).items ?? [])
				: [];
			if (
				this.status === 'stopped' &&
				!this.now &&
				!this.radio &&
				items.length > 0 &&
				this.lastQueueIdle
			) {
				this.advance();
			}
			this.lastQueueIdle = items.length === 0;
			this.maybeStartRadio();
		});
	}

	// ---- main controls ------------------------------------------------------

	async play(item: QueueItem, opts: { announce?: boolean } = {}): Promise<void> {
		this.stopRadio();
		this.userPaused = false;
		this.alonePaused = false;
		if (this.now) this.finishCurrent('replaced', { recordHistory: true });
		this.status = 'connecting';
		this.emitStatus();
		const seek = this.pendingSeekSec;
		this.pendingSeekSec = 0;
		// Use a pre-resolved prefetch when it matches this item (gapless).
		const prefetchPromise = this.takePrefetch(item);
		const resolved =
			(prefetchPromise ? await prefetchPromise : null) ?? (await this.resolveItem(item));
		if (!resolved) {
			this.deps.announce(`Could not play "${item.track.title}" — see logs.`);
			this.status = 'stopped';
			this.emitStatus();
			this.advance();
			return;
		}
		this.startPipeline(item, resolved, seek, resolved.isLive || Boolean(resolved.isStream));
		if (opts.announce !== false && resolved.substitutedFrom) {
			this.deps.announce(
				`Fallback: playing "${resolved.title}" via ${resolved.provider} ` +
					`(match ${(resolved.matchConfidence ?? 0).toFixed(2)}) because ${resolved.substitutedFrom} was unavailable.`,
			);
		}
		this.tracksPlayed += 1;
		this.emitStatus();
	}

	/** Play a fully-resolved track immediately (used by pick/offer flow). */
	async playResolved(track: ResolvedTrack, by: { name: string; uid?: string; username?: string; origin: 'ts3' | 'web' | 'system' }): Promise<void> {
		const item: QueueItem = {
			id: `q${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`,
			track: toTrackMeta(track),
			addedAt: Date.now(),
			addedBy: { name: by.name, uid: by.uid, username: by.username, origin: by.origin },
		};
		await this.play(item);
	}

	pause(): void {
		if (!this.now) return;
		this.userPaused = true;
		this.now.pipeline.pause();
		this.status = 'paused';
		this.emitStatus();
	}

	resume(): void {
		if (!this.now) return;
		if (this.status !== 'paused') return;
		this.userPaused = false;
		this.alonePaused = false;
		if (!this.flowPaused) this.now.pipeline.resume();
		this.status = 'playing';
		this.emitStatus();
	}

	togglePause(): void {
		if (this.status === 'playing') this.pause();
		else if (this.status === 'paused') this.resume();
	}

	stop(): void {
		if (this.now) this.finishCurrent('stopped', { recordHistory: true });
		this.stopRadio();
		this.playedList = [];
		this.status = 'stopped';
		this.emitStatus();
		this.saveSnapshot();
	}

	skip(by?: string): void {
		if (this.now) {
			this.finishCurrent('skipped', { recordHistory: true, by });
			this.advance();
		} else if (this.radio) {
			this.stopRadio(true);
		}
	}

	previous(): void {
		const prev = this.playedList.pop();
		if (!prev) {
			this.seek(0);
			return;
		}
		if (this.now) this.finishCurrent('previous', { recordHistory: true });
		void this.play(prev);
	}

	seek(sec: number): void {
		if (!this.now) return;
		const item = this.now.item;
		this.finishCurrent('seek', { recordHistory: false });
		this.pendingSeekSec = Math.max(0, sec);
		void this.play(item);
	}

	private pendingSeekSec = 0;

	setVolume(volume: number, by?: string): void {
		this.volume = Math.max(0, Math.min(150, Math.round(volume)));
		this.now?.pipeline.setGain(this.volume / 100);
		this.log.info(`Volume set to ${this.volume}%${by ? ` by ${by}` : ''}`);
		this.emitStatus();
	}

	setRepeat(mode: 'off' | 'track' | 'queue'): void {
		this.repeat = mode;
		this.emitStatus();
	}

	setShuffle(on: boolean): void {
		this.shuffleOn = on;
		if (on) this.deps.queue.shuffle();
		this.emitStatus();
	}

	// ---- resolution + pipeline ------------------------------------------------

	private async resolveItem(item: QueueItem): Promise<ResolvedTrack | null> {
		try {
			const resolution = await this.deps.resolver.resolveRequest(item.track.originalUrl);
			if (resolution.kind === 'track') return resolution.track;
			if (resolution.kind === 'offer') {
				// Queue items already resolved once; a re-offer means the track
				// became unavailable — try the best candidate automatically.
				const best = resolution.candidates[0];
				if (best) {
					const track = await this.deps.resolver.resolveSearchResultToTrack(best.result);
					if (track) {
						return { ...track, substitutedFrom: item.track.provider, matchConfidence: best.score.confidence };
					}
				}
			}
			this.log.warn(`Could not resolve "${item.track.title}": ${resolution.kind}`);
			return null;
		} catch (err) {
			this.log.error(`Resolve error for "${item.track.title}": ${err instanceof Error ? err.message : String(err)}`);
			return null;
		}
	}

	private startPipeline(item: QueueItem, resolved: ResolvedTrack, seekSec: number, isLive: boolean): void {
		const settings = this.deps.config.get().audio;
		const pipeline = this.deps.createPipeline(
			{
				url: resolved.streamUrl,
				headers: resolved.streamHeaders,
				seekSec: seekSec > 0 ? seekSec : undefined,
				isStream: isLive,
				parseIcy: false,
			},
			this.volume / 100,
		);
		pipeline.on('data', (chunk: Buffer) => {
			this.deps.sink.writePcm(chunk);
		});
		pipeline.on('metadata', () => void 0);
		pipeline.on('end', () => {
			if (this.now?.pipeline === pipeline) {
				this.finishCurrent('completed', { recordHistory: true });
				this.advance();
			}
		});
		pipeline.on('error', (err: MediaError) => {
			if (this.now?.pipeline !== pipeline) return;
			this.deps.announce(`Playback error: ${err.message}`);
			this.finishCurrent('error', { recordHistory: false });
			this.advance();
		});
		this.deps.sink.startAudio(settings.channels);
		void pipeline.start();
		this.now = { item, pipeline, positionBaseSec: seekSec };
		this.status = 'playing';
		this.votes.clear();
		this.checkAutoPause();
	}

	private finishCurrent(
		reason: 'completed' | 'skipped' | 'stopped' | 'error' | 'replaced' | 'previous' | 'seek',
		opts: { recordHistory: boolean; by?: string },
	): void {
		const current = this.now;
		if (!current) return;
		this.now = null;
		try {
			current.pipeline.stop();
		} catch {
			/* ignore */
		}
		if (opts.recordHistory) {
			const playedSec = this.positionSecOf(current);
			if (reason === 'completed' || playedSec >= MIN_HISTORY_SEC) {
				try {
					this.deps.library.addHistory({
						track: current.item.track,
						listeners: this.deps.getListeners().length,
						addedBy: current.item.addedBy.name,
					});
					this.deps.events.emit('history:changed');
				} catch (err) {
					this.log.debug(`History write failed: ${String(err)}`);
				}
			}
		}
		if (reason === 'completed' || reason === 'skipped' || reason === 'stopped' || reason === 'error' || reason === 'replaced') {
			this.playedList.push(current.item);
			if (this.playedList.length > 500) this.playedList.shift();
		}
		this.log.debug(`Track ${reason}: "${current.item.track.title}"`);
	}

	private positionSecOf(state: NowPlayingState): number {
		const settings = this.deps.config.get().audio;
		const bytesPerSec = 48000 * (settings.channels === 'stereo' ? 2 : 1) * 2;
		// Position = what the sidecar pacer has actually played, not what
		// FFmpeg has decoded into the buffer ahead of it.
		const bufferedBytes = Math.min(state.pipeline.bytesDecoded, this.bufferedMs * (bytesPerSec / 1000));
		return Math.max(0, state.positionBaseSec + (state.pipeline.bytesDecoded - bufferedBytes) / bytesPerSec);
	}

	positionSec(): number {
		return this.now ? this.positionSecOf(this.now) : 0;
	}

	durationSec(): number | undefined {
		return this.now?.item.track.durationSec;
	}

	private advance(): void {
		if (this.repeat === 'track' && this.playedList.length > 0) {
			const last = this.playedList[this.playedList.length - 1]!;
			void this.play(last);
			return;
		}
		const next = this.deps.queue.takeNext();
		if (next) {
			void this.play(next);
			return;
		}
		if (this.repeat === 'queue' && this.playedList.length > 0) {
			const cycle = [...this.playedList];
			this.playedList = [];
			for (const item of cycle) this.deps.queue.insertItem(item, this.deps.queue.length + 1);
			const first = this.deps.queue.takeNext();
			if (first) {
				void this.play(first);
				return;
			}
		}
		this.status = 'stopped';
		this.emitStatus();
		this.saveSnapshot();
		this.maybeStartRadio();
	}

	// ---- gapless prefetch ---------------------------------------------------

	/** Called from the periodic tick: start resolving the next track early. */
	private maybePrefetch(): void {
		const settings = this.deps.config.get();
		if (!settings.automation.prefetchNext || !this.now) return;
		const duration = this.now.item.track.durationSec;
		if (!duration) return;
		const next = this.deps.queue.peekNext();
		if (!next || this.prefetch?.item === next) return;
		if (this.positionSec() >= duration - settings.audio.prefetchSec) {
			this.log.debug(`Prefetching next track: "${next.track.title}"`);
			this.prefetch = {
				item: next,
				promise: this.resolveItem(next).catch(() => null),
			};
		}
	}

	private takePrefetch(item: QueueItem): Promise<ResolvedTrack | null> | null {
		if (this.prefetch?.item === item) {
			const promise = this.prefetch.promise;
			this.prefetch = null;
			return promise;
		}
		this.prefetch = null;
		return null;
	}

	// ---- radio / Auto-DJ ------------------------------------------------------

	private maybeStartRadio(): void {
		const settings = this.deps.config.get().radio;
		if (!settings.enabled || !settings.autoPlayWhenEmpty) return;
		if (this.now || this.radio || this.deps.queue.length > 0) return;
		if (this.status === 'connecting') return;
		if (this.stoppingRadio) return;
		const stations = this.deps.library.stations().filter((s) => s.enabled);
		if (stations.length === 0) return;
		this.startRadio(stations[0]!, stations);
	}

	startRadio(station: RadioStation, chain?: RadioStation[]): void {
		this.stopRadio();
		if (this.now) this.finishCurrent('stopped', { recordHistory: true });
		const stations = chain ?? this.deps.library.stations().filter((s) => s.enabled);
		this.playRadioStation(station, stations);
	}

	private playRadioStation(station: RadioStation, stations: RadioStation[]): void {
		const settings = this.deps.config.get().radio;
		if (settings.announceTransitions) {
			this.deps.announce(`📻 Radio: ${station.name}`);
		}
		const pipeline = this.deps.createPipeline(
			{ url: station.url, isStream: true, parseIcy: true },
			this.volume / 100,
		);
		pipeline.on('data', (chunk: Buffer) => {
			this.deps.sink.writePcm(chunk);
		});
		pipeline.on('metadata', (title: string) => {
			this.radioTitle = title;
			this.emitStatus();
		});
		pipeline.on('end', () => this.onRadioEnded('ended', station, stations));
		pipeline.on('error', (err: MediaError) => {
			this.log.warn(`Radio "${station.name}" error: ${err.message}`);
			this.onRadioEnded('error', station, stations);
		});
		this.radio = { station, pipeline, stationFailures: this.radio?.stationFailures ?? 0 };
		this.radioTitle = '';
		this.status = 'radio';
		this.deps.sink.startAudio(this.deps.config.get().audio.channels);
		void pipeline.start();
		this.emitStatus();
	}

	private onRadioEnded(reason: 'ended' | 'error', station: RadioStation, stations: RadioStation[]): void {
		if (this.stoppingRadio || this.radio?.station.id !== station.id) return;
		const settings = this.deps.config.get().radio;
		this.radio = null;
		this.radioTitle = '';
		const failures = (this.lastStationFailures.get(station.id) ?? 0) + (reason === 'error' ? 1 : 0);
		this.lastStationFailures.set(station.id, failures);
		if (failures >= settings.chainFallbackAfterFailures) {
			this.lastStationFailures.set(station.id, 0);
			const idx = stations.findIndex((s) => s.id === station.id);
			const next = stations[(idx + 1) % stations.length];
			if (next && next.id !== station.id) {
				this.deps.announce(`📻 Switching to fallback station: ${next.name}`);
				this.playRadioStation(next, stations);
				return;
			}
		}
		if (reason === 'error') {
			this.log.info(`Reconnecting radio "${station.name}" in ${settings.reconnectDelaySec}s`);
			setTimeout(() => {
				if (this.stoppingRadio || this.now || this.radio) return;
				this.playRadioStation(station, stations);
			}, settings.reconnectDelaySec * 1000);
		} else {
			// Clean end of a live stream = it closed; try to reconnect.
			setTimeout(() => {
				if (this.stoppingRadio || this.now || this.radio) return;
				this.playRadioStation(station, stations);
			}, settings.reconnectDelaySec * 1000);
		}
	}

	private lastStationFailures = new Map<number, number>();

	stopRadio(clearStatus = false): void {
		if (!this.radio) {
			if (clearStatus && this.status === 'radio') {
				this.status = 'stopped';
				this.emitStatus();
			}
			return;
		}
		this.stoppingRadio = true;
		const settings = this.deps.config.get().radio;
		if (settings.announceTransitions) this.deps.announce('📻 Radio stopped');
		try {
			this.radio.pipeline.stop();
		} catch {
			/* ignore */
		}
		this.radio = null;
		this.radioTitle = '';
		if (clearStatus) {
			this.status = 'stopped';
		}
		this.emitStatus();
		// Allow the next radio start to pass the guard.
		setTimeout(() => {
			this.stoppingRadio = false;
		}, 1000);
	}

	// ---- automatic behavior --------------------------------------------------

	private onBufferLevel(ms: number, high: boolean): void {
		this.bufferedMs = ms;
		if (!this.now) return;
		const target = this.deps.config.get().audio.bufferMs;
		if (high && ms >= target * 0.85) {
			if (!this.flowPaused) {
				this.flowPaused = true;
				this.now.pipeline.pause();
			}
		} else if (this.flowPaused && ms <= target * 0.4) {
			this.flowPaused = false;
			if (!this.userPaused && !this.alonePaused) this.now.pipeline.resume();
		}
	}

	private checkAutoPause(): void {
		const settings = this.deps.config.get().automation;
		if (settings.mode247) return;
		const listeners = this.deps.getListeners();
		if (this.status === 'playing' && settings.pauseWhenAlone && listeners.length === 0) {
			if (!this.userPaused && !this.alonePaused) {
				this.alonePaused = true;
				this.now?.pipeline.pause();
				this.status = 'paused';
				this.log.info('Auto-paused: nobody is listening');
				this.emitStatus();
			}
		} else if (this.status === 'paused' && this.alonePaused && listeners.length > 0) {
			if (settings.resumeOnReturn && !this.userPaused) {
				this.alonePaused = false;
				this.now?.pipeline.resume();
				this.status = 'playing';
				this.log.info('Resumed: listeners returned');
				this.emitStatus();
			}
		}
	}

	// ---- vote skip -----------------------------------------------------------

	voteSkip(actor: { uid: string; name: string }): { outcome: 'voted' | 'skipped' | 'no-track' | 'not-allowed'; votes: number; needed: number } {
		const settings = this.deps.config.get().permissions;
		if (!this.now) return { outcome: 'no-track', votes: 0, needed: 0 };
		if (!settings.voteSkipEnabled) return { outcome: 'not-allowed', votes: 0, needed: 0 };
		const listeners = this.deps.getListeners();
		let eligible = Math.max(1, listeners.length);
		if (settings.voteSkipExcludeRequester && this.now.item.addedBy.uid) {
			eligible = Math.max(1, eligible - (listeners.some((l) => l.uid === this.now?.item.addedBy.uid) ? 1 : 0));
		}
		const needed = Math.max(1, Math.ceil((eligible * settings.voteSkipThresholdPct) / 100));
		this.votes.add(actor.uid);
		if (this.votes.size >= needed) {
			this.votes.clear();
			this.skip(actor.name);
			return { outcome: 'skipped', votes: 0, needed };
		}
		return { outcome: 'voted', votes: this.votes.size, needed };
	}

	// ---- persistence ----------------------------------------------------------

	startSnapshots(): void {
		this.snapshotTimer = setInterval(() => {
			this.maybePrefetch();
			this.saveSnapshot();
		}, this.deps.config.get().advanced.snapshotIntervalSec * 1000);
		// Auto-pause is also evaluated on ts3:clients events (connection
		// state changes) — but NOT on the periodic tick, so an offline
		// TeamSpeak connection never pauses playback by itself.
	}

	saveSnapshot(): void {
		try {
			this.deps.runtime.saveQueue(this.deps.queue.snapshot(), this.now?.item ?? null, this.positionSec());
			this.deps.runtime.saveSnapshot({
				volume: this.volume,
				repeat: this.repeat,
				radioStationId: this.radio?.station.id ?? null,
				status: this.status,
			});
		} catch (err) {
			this.log.debug(`Snapshot failed: ${String(err)}`);
		}
	}

	/** Restore queue + position after a restart (paused, at the saved spot). */
	restoreFromSnapshot(): boolean {
		const settings = this.deps.config.get().automation;
		if (!settings.restorePlaybackState) return false;
		const saved = this.deps.runtime.loadQueue();
		if (saved.items.length === 0) return false;
		const resumeIdx = saved.nowItemId ? saved.items.findIndex((i) => i.id === saved.nowItemId) : -1;
		if (resumeIdx === -1) {
			this.deps.queue.restore(saved.items);
			return true;
		}
		const resume = saved.items[resumeIdx]!;
		const upcoming = saved.items.filter((_, i) => i !== resumeIdx);
		this.deps.queue.restore(upcoming);
		this.pendingSeekSec = Math.max(0, saved.nowPositionSec - 5);
		void this.play(resume, { announce: false }).then(() => {
			// Restore paused at the saved position, ready to resume.
			this.pause();
		});
		this.log.info(`Restored playback state: "${resume.track.title}" at ${Math.round(saved.nowPositionSec)}s (paused), ${upcoming.length} queued`);
		return true;
	}

	// ---- events ------------------------------------------------------------------

	private emitStatus(): void {
		this.deps.events.emit('playback:status', {
			status: this.status,
			volume: this.volume,
			repeat: this.repeat,
			shuffle: this.shuffleOn,
		});
		this.saveSnapshot();
	}

	stopTimers(): void {
		if (this.snapshotTimer) clearInterval(this.snapshotTimer);
	}

	/** Structured view for the state snapshot. */
	view() {
		return {
			status: this.status,
			volume: this.volume,
			repeat: this.repeat,
			shuffle: this.shuffleOn,
			bufferedMs: this.bufferedMs,
			now: this.now
				? {
						item: this.now.item,
						positionSec: this.positionSec(),
						durationSec: this.now.item.track.durationSec,
						startedAt: Date.now(),
					}
				: null,
			radioStation: this.radio?.station ?? null,
			radioTitle: this.radioTitle || undefined,
		};
	}
}
