import type { WebSocket } from 'ws';
import type { EventBus } from '@cadence/core';
import type { ProxyManager } from '@cadence/media';
import type { Ts3Connection } from '@cadence/ts3';
import type { PlaybackController, QueueManager } from '@cadence/playback';
import type { LibraryStore } from '@cadence/core';
import type { BotStats, RealtimeEvent, StateSnapshot } from '@cadence/shared';
import { APP_NAME, APP_VERSION } from '@cadence/shared';

export interface StateDeps {
	events: EventBus;
	connection: Ts3Connection;
	playback: PlaybackController;
	queue: QueueManager;
	library: LibraryStore;
	proxy: ProxyManager;
}

/** Tracks CPU/memory and session counters for the snapshot. */
export class StatsCollector {
	private lastCpu = process.cpuUsage();
	private lastCpuAt = process.hrtime.bigint();
	cpuPercent = 0;

	sample(): void {
		const now = process.hrtime.bigint();
		const cpu = process.cpuUsage();
		const elapsedNs = Number(now - this.lastCpuAt);
		if (elapsedNs > 0) {
			const usedUs = (cpu.user - this.lastCpu.user) + (cpu.system - this.lastCpu.system);
			this.cpuPercent = Math.max(0, Math.min(100, (usedUs / (elapsedNs / 1000)) * 100));
		}
		this.lastCpu = cpu;
		this.lastCpuAt = now;
	}

	memoryMB(): number {
		return Math.round(process.memoryUsage().rss / (1024 * 1024));
	}
}

/**
 * Builds the full state snapshot and pushes realtime updates to
 * connected dashboards over WebSocket.
 */
export class RealtimeHub {
	private clients = new Set<WebSocket>();
	private stats = new StatsCollector();
	private startedAt = Date.now();
	private providerCalls = 0;
	private snapshotCache: StateSnapshot | null = null;

	constructor(private deps: StateDeps) {
		const bus = deps.events;
		bus.on('playback:status', () => this.broadcast({ t: 'playback', data: this.playbackView() }));
		bus.on('queue:changed', (data) => this.broadcast({ t: 'queue', data: this.queueView(data) }));
		bus.on('ts3:state', () => this.broadcast({ t: 'ts3', data: this.ts3View() }));
		bus.on('ts3:clients', () => this.broadcast({ t: 'ts3', data: this.ts3View() }));
		bus.on('ts3:channels', () => this.broadcast({ t: 'ts3', data: this.ts3View() }));
		bus.on('ts3:connected', () => this.broadcast({ t: 'activity', data: { at: Date.now(), kind: 'ts3', text: 'Connected to TeamSpeak' } }));
		bus.on('ts3:disconnected', (info) => {
			const i = info as { error?: string } | undefined;
			this.broadcast({
				t: 'activity',
				data: { at: Date.now(), kind: 'ts3', text: `Disconnected${i?.error ? `: ${i.error}` : ''}` },
			});
		});
		bus.on('history:changed', () => this.broadcast({ t: 'history', data: this.deps.library.history(50) }));
		bus.on('proxy:status', (status) => this.broadcast({ t: 'proxy', data: status as never }));
		this.providerCalls = 0;
		bus.on('stats', (data) => this.broadcast({ t: 'stats', data: data as BotStats }));
	}

	getProviderCalls(): number {
		return this.providerCalls;
	}

	addProviderCall(): void {
		this.providerCalls += 1;
	}

	register(ws: WebSocket): void {
		this.clients.add(ws);
		ws.on('close', () => this.clients.delete(ws));
		ws.on('error', () => this.clients.delete(ws));
	}

	broadcast(frame: RealtimeEvent): void {
		this.invalidateCache();
		if (this.clients.size === 0) return;
		const payload = JSON.stringify(frame);
		for (const ws of this.clients) {
			if (ws.readyState === ws.OPEN) ws.send(payload);
		}
	}

	broadcastActivity(kind: string, text: string, actor?: string): void {
		this.broadcast({ t: 'activity', data: { at: Date.now(), kind, text, actor } });
	}

	private invalidateCache(): void {
		this.snapshotCache = null;
	}

	// ---- snapshot sections ----

	private playbackView(): StateSnapshot['playback'] {
		const view = this.deps.playback.view();
		return {
			status: view.status,
			volume: view.volume,
			repeat: view.repeat,
			shuffle: view.shuffle,
			now: view.now,
			bufferedMs: view.bufferedMs,
			radioStation: view.radioStation,
			radioTitle: view.radioTitle,
		};
	}

	private queueView(data?: unknown): StateSnapshot['queue'] {
		const q = data as { items?: StateSnapshot['queue']['items']; totalSec?: number } | undefined;
		if (q && Array.isArray(q.items)) {
			return { items: q.items, totalSec: q.totalSec ?? 0 };
		}
		return { items: [...this.deps.queue.list], totalSec: this.deps.queue.totalSec() };
	}

	private ts3View(): StateSnapshot['ts3'] {
		const s = this.deps.connection.state;
		return {
			connected: s.connected,
			connecting: s.connecting,
			host: s.host,
			port: s.port,
			nickname: s.nickname,
			channel: s.channel ? { id: s.channel.id, name: s.channel.name, parentId: s.channel.parentId ?? 0, clientCount: s.channel.clientCount ?? 0 } : null,
			clientId: s.clientId,
			listeners: s.channelClients,
			channels: s.channels,
			serverName: s.serverName,
			error: s.error,
		};
	}

	statsView(): BotStats {
		this.stats.sample();
		return {
			uptimeSec: Math.round((Date.now() - this.startedAt) / 1000),
			cpuPercent: Math.round(this.stats.cpuPercent),
			memoryMB: this.stats.memoryMB(),
			tracksPlayed: this.deps.playback.tracksPlayed,
			providerCalls: this.getProviderCalls(),
			proxyRequests: this.deps.proxy.getStatus().requests,
			sidecarRestarts: this.deps.connection.client?.restartCount ?? 0,
		};
	}

	snapshot(): StateSnapshot {
		if (this.snapshotCache) return this.snapshotCache;
		const snap: StateSnapshot = {
			bot: { name: APP_NAME, version: APP_VERSION, startedAt: this.startedAt },
			ts3: this.ts3View(),
			playback: this.playbackView(),
			queue: this.queueView(),
			history: this.deps.library.history(50),
			proxy: this.deps.proxy.getStatus(),
			stats: this.statsView(),
		};
		this.snapshotCache = snap;
		return snap;
	}
}
