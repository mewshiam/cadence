import type { Db } from './db.js';
import type { QueueItem, TrackMeta } from '@cadence/shared';

/**
 * Runtime persistence: settings KV, queue snapshot, playback state snapshot,
 * proxy connection state.
 */
export class RuntimeStore {
	constructor(private db: Db) {}

	// ---- settings ---------------------------------------------------------

	getSetting(key: string): unknown {
		const row = this.db.prepare('SELECT value FROM settings WHERE key = ?').get(key) as { value: string } | undefined;
		return row ? JSON.parse(row.value) : undefined;
	}

	setSetting(key: string, value: unknown): void {
		this.db
			.prepare(
				'INSERT INTO settings (key, value, updated_at) VALUES (?, ?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at',
			)
			.run(key, JSON.stringify(value), Date.now());
	}

	deleteSetting(key: string): void {
		this.db.prepare('DELETE FROM settings WHERE key = ?').run(key);
	}

	// ---- queue snapshot ------------------------------------------------------

	saveQueue(items: QueueItem[], nowItem: QueueItem | null, nowPositionSec: number): void {
		this.db.tx(() => {
			this.db.prepare('DELETE FROM queue_items').run();
			const insert = this.db.prepare(
				'INSERT INTO queue_items (id, position, title, artist, provider, provider_track_id, original_url, thumbnail_url, duration_sec, is_live, added_at, added_by_name, added_by_uid, added_by_origin) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)',
			);
			const all = nowItem ? [nowItem, ...items] : items;
			all.forEach((item, position) => {
				insert.run(
					item.id,
					position,
					item.track.title,
					item.track.artist ?? null,
					item.track.provider,
					item.track.providerTrackId ?? null,
					item.track.originalUrl,
					item.track.thumbnailUrl ?? null,
					item.track.durationSec ?? null,
					item.track.isLive ? 1 : 0,
					item.addedAt,
					item.addedBy.name,
					item.addedBy.uid ?? null,
					item.addedBy.origin,
				);
			});
			this.saveSnapshot({ nowItemId: nowItem?.id ?? null, nowPositionSec });
		});
	}

	loadQueue(): { items: QueueItem[]; nowItemId: string | null; nowPositionSec: number } {
		const rows = this.db.prepare('SELECT * FROM queue_items ORDER BY position').all() as Record<string, unknown>[];
		const items: QueueItem[] = rows.map((r) => ({
			id: r.id as string,
			addedAt: r.added_at as number,
			addedBy: {
				name: (r.added_by_name as string | null) ?? 'unknown',
				uid: (r.added_by_uid as string | null) ?? undefined,
				origin: (r.added_by_origin as QueueItem['addedBy']['origin']) ?? 'system',
			},
			track: this.rowToTrack(r),
		}));
		const snapshot = this.loadSnapshot();
		return {
			items,
			nowItemId: (snapshot?.nowItemId as string | undefined) ?? null,
			nowPositionSec: (snapshot?.nowPositionSec as number | undefined) ?? 0,
		};
	}

	clearQueueSnapshot(): void {
		this.db.tx(() => {
			this.db.prepare('DELETE FROM queue_items').run();
			this.db.prepare('DELETE FROM state_snapshot').run();
		});
	}

	private rowToTrack(r: Record<string, unknown>): TrackMeta {
		return {
			title: r.title as string,
			artist: (r.artist as string | null) ?? undefined,
			durationSec: (r.duration_sec as number | null) ?? undefined,
			thumbnailUrl: (r.thumbnail_url as string | null) ?? undefined,
			provider: r.provider as string,
			providerTrackId: (r.provider_track_id as string | null) ?? undefined,
			originalUrl: r.original_url as string,
			isLive: Boolean(r.is_live),
		};
	}

	// ---- playback state snapshot ---------------------------------------------

	saveSnapshot(data: { nowItemId?: string | null; nowPositionSec?: number; volume?: number; repeat?: string; shuffle?: boolean; radioStationId?: number | null; status?: string }): void {
		const existing = this.loadSnapshot() ?? {};
		const merged = { ...existing, ...data, updatedAt: Date.now() };
		this.db
			.prepare(
				'INSERT INTO state_snapshot (id, data, updated_at) VALUES (1, ?, ?) ON CONFLICT(id) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at',
			)
			.run(JSON.stringify(merged), Date.now());
	}

	loadSnapshot(): Record<string, unknown> | null {
		const row = this.db.prepare('SELECT data FROM state_snapshot WHERE id = 1').get() as { data: string } | undefined;
		return row ? (JSON.parse(row.data) as Record<string, unknown>) : null;
	}

	// ---- proxy state -----------------------------------------------------------

	saveProxyState(patch: { lastSuccessAt?: number; lastError?: string | null; lastErrorAt?: number }): void {
		const existing = this.loadProxyState();
		const merged = {
			lastSuccessAt: patch.lastSuccessAt ?? existing?.lastSuccessAt ?? null,
			lastError: patch.lastError !== undefined ? patch.lastError : existing?.lastError ?? null,
			lastErrorAt: patch.lastErrorAt ?? existing?.lastErrorAt ?? null,
		};
		this.db
			.prepare(
				'INSERT INTO proxy_state (id, last_success_at, last_error, last_error_at) VALUES (1, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET last_success_at = excluded.last_success_at, last_error = excluded.last_error, last_error_at = excluded.last_error_at',
			)
			.run(merged.lastSuccessAt, merged.lastError, merged.lastErrorAt);
	}

	loadProxyState(): { lastSuccessAt: number | null; lastError: string | null; lastErrorAt: number | null } {
		const row = this.db.prepare('SELECT * FROM proxy_state WHERE id = 1').get() as Record<string, unknown> | undefined;
		if (!row) return { lastSuccessAt: null, lastError: null, lastErrorAt: null };
		return {
			lastSuccessAt: (row.last_success_at as number | null) ?? null,
			lastError: (row.last_error as string | null) ?? null,
			lastErrorAt: (row.last_error_at as number | null) ?? null,
		};
	}
}
