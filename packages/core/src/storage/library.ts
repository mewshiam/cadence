import type { Db } from './db.js';
import type { HistoryEntry, RadioStation, TrackMeta } from '@cadence/shared';

export interface PlaylistRecord {
	id: number;
	name: string;
	ownerUid: string | null;
	ownerUserId: number | null;
	createdAt: number;
	updatedAt: number;
}

export interface PlaylistItemRecord {
	id: number;
	playlistId: number;
	position: number;
	track: TrackMeta;
	addedAt: number;
	addedBy: string | null;
}

export class LibraryStore {
	constructor(private db: Db) {}

	// ---- playlists ------------------------------------------------------

	listPlaylists(): PlaylistRecord[] {
		const rows = this.db.prepare('SELECT * FROM playlists ORDER BY name').all() as Record<string, unknown>[];
		return rows.map((r) => ({
			id: r.id as number,
			name: r.name as string,
			ownerUid: (r.owner_uid as string | null) ?? null,
			ownerUserId: (r.owner_user_id as number | null) ?? null,
			createdAt: r.created_at as number,
			updatedAt: r.updated_at as number,
		}));
	}

	getPlaylist(id: number): PlaylistRecord | null {
		const r = this.db.prepare('SELECT * FROM playlists WHERE id = ?').get(id) as Record<string, unknown> | undefined;
		if (!r) return null;
		return {
			id: r.id as number,
			name: r.name as string,
			ownerUid: (r.owner_uid as string | null) ?? null,
			ownerUserId: (r.owner_user_id as number | null) ?? null,
			createdAt: r.created_at as number,
			updatedAt: r.updated_at as number,
		};
	}

	createPlaylist(name: string, ownerUid: string | null, ownerUserId: number | null): PlaylistRecord {
		const now = Date.now();
		const res = this.db
			.prepare('INSERT INTO playlists (name, owner_uid, owner_user_id, created_at, updated_at) VALUES (?, ?, ?, ?, ?)')
			.run(name, ownerUid, ownerUserId, now, now);
		return { id: Number(res.lastInsertRowid), name, ownerUid, ownerUserId, createdAt: now, updatedAt: now };
	}

	renamePlaylist(id: number, name: string): void {
		this.db.prepare('UPDATE playlists SET name = ?, updated_at = ? WHERE id = ?').run(name, Date.now(), id);
	}

	deletePlaylist(id: number): void {
		this.db.prepare('DELETE FROM playlists WHERE id = ?').run(id);
	}

	playlistItems(playlistId: number): PlaylistItemRecord[] {
		const rows = this.db
			.prepare('SELECT * FROM playlist_items WHERE playlist_id = ? ORDER BY position')
			.all(playlistId) as Record<string, unknown>[];
		return rows.map((r) => ({
			id: r.id as number,
			playlistId: r.playlist_id as number,
			position: r.position as number,
			addedAt: r.added_at as number,
			addedBy: (r.added_by as string | null) ?? null,
			track: {
				title: r.title as string,
				artist: (r.artist as string | null) ?? undefined,
				durationSec: (r.duration_sec as number | null) ?? undefined,
				thumbnailUrl: (r.thumbnail_url as string | null) ?? undefined,
				provider: r.provider as string,
				originalUrl: r.original_url as string,
				isLive: Boolean(r.is_live ?? 0),
			},
		}));
	}

	/** Insert tracks at the end (or a given position) of a playlist. */
	addPlaylistItems(playlistId: number, tracks: TrackMeta[], addedBy: string | null): void {
		this.db.tx(() => {
			const maxRow = this.db
				.prepare('SELECT COALESCE(MAX(position), -1) AS max FROM playlist_items WHERE playlist_id = ?')
				.get(playlistId) as { max: number };
			let pos = maxRow.max + 1;
			const insert = this.db.prepare(
				'INSERT INTO playlist_items (playlist_id, position, title, artist, provider, original_url, duration_sec, thumbnail_url, added_at, added_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)',
			);
			for (const t of tracks) {
				insert.run(
					playlistId,
					pos,
					t.title,
					t.artist ?? null,
					t.provider,
					t.originalUrl,
					t.durationSec ?? null,
					t.thumbnailUrl ?? null,
					Date.now(),
					addedBy,
				);
				pos += 1;
			}
			this.db.prepare('UPDATE playlists SET updated_at = ? WHERE id = ?').run(Date.now(), playlistId);
		});
	}

	removePlaylistItem(playlistId: number, itemId: number): void {
		this.db.tx(() => {
			this.db.prepare('DELETE FROM playlist_items WHERE playlist_id = ? AND id = ?').run(playlistId, itemId);
			this.renumberPlaylist(playlistId);
		});
	}

	movePlaylistItem(playlistId: number, itemId: number, newPosition: number): void {
		this.db.tx(() => {
			const items = this.playlistItems(playlistId);
			const idx = items.findIndex((i) => i.id === itemId);
			if (idx === -1) return;
			const [moved] = items.splice(idx, 1);
			if (!moved) return;
			items.splice(Math.max(0, Math.min(newPosition, items.length)), 0, moved);
			const update = this.db.prepare('UPDATE playlist_items SET position = ? WHERE id = ?');
			items.forEach((item, i) => update.run(i, item.id));
		});
	}

	private renumberPlaylist(playlistId: number): void {
		const items = this.playlistItems(playlistId);
		const update = this.db.prepare('UPDATE playlist_items SET position = ? WHERE id = ?');
		items.forEach((item, i) => update.run(i, item.id));
	}

	// ---- history ----------------------------------------------------------

	addHistory(entry: {
		track: TrackMeta;
		listeners: number | null;
		addedBy?: string;
	}): void {
		this.db
			.prepare(
				'INSERT INTO history (title, artist, provider, original_url, thumbnail_url, played_at, duration_sec, listeners, added_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)',
			)
			.run(
				entry.track.title,
				entry.track.artist ?? null,
				entry.track.provider,
				entry.track.originalUrl,
				entry.track.thumbnailUrl ?? null,
				Date.now(),
				entry.track.durationSec ?? null,
				entry.listeners,
				entry.addedBy ?? null,
			);
		const cap = this.db.prepare('SELECT COUNT(*) AS c FROM history').get() as { c: number };
		if (cap.c > 5000) {
			this.db.exec(
				"DELETE FROM history WHERE id NOT IN (SELECT id FROM history ORDER BY played_at DESC LIMIT 5000)",
			);
		}
	}

	history(limit = 50, offset = 0): HistoryEntry[] {
		const rows = this.db
			.prepare('SELECT * FROM history ORDER BY played_at DESC LIMIT ? OFFSET ?')
			.all(limit, offset) as Record<string, unknown>[];
		return rows.map((r) => ({
			id: r.id as number,
			title: r.title as string,
			artist: (r.artist as string | null) ?? undefined,
			provider: r.provider as string,
			originalUrl: r.original_url as string,
			thumbnailUrl: (r.thumbnail_url as string | null) ?? undefined,
			playedAt: r.played_at as number,
			durationSec: (r.duration_sec as number | null) ?? undefined,
			listeners: (r.listeners as number | null) ?? null,
			addedBy: (r.added_by as string | null) ?? undefined,
		}));
	}

	/** Tracks played recently (used for "recently played" and dedup decisions). */
	recentlyPlayed(limit = 10): HistoryEntry[] {
		return this.history(limit, 0);
	}

	// ---- radio stations ----------------------------------------------------

	stations(): RadioStation[] {
		const rows = this.db
			.prepare('SELECT * FROM radio_stations ORDER BY sort_order, id')
			.all() as Record<string, unknown>[];
		return rows.map((r) => ({
			id: r.id as number,
			name: r.name as string,
			url: r.url as string,
			homepage: (r.homepage as string | null) ?? undefined,
			genre: (r.genre as string | null) ?? undefined,
			order: r.sort_order as number,
			enabled: Boolean(r.enabled),
		}));
	}

	addStation(station: { name: string; url: string; homepage?: string; genre?: string }): RadioStation {
		const maxRow = this.db.prepare('SELECT COALESCE(MAX(sort_order), -1) AS max FROM radio_stations').get() as {
			max: number;
		};
		const res = this.db
			.prepare('INSERT INTO radio_stations (name, url, homepage, genre, sort_order, enabled) VALUES (?, ?, ?, ?, ?, 1)')
			.run(station.name, station.url, station.homepage ?? null, station.genre ?? null, maxRow.max + 1);
		return {
			id: Number(res.lastInsertRowid),
			name: station.name,
			url: station.url,
			homepage: station.homepage,
			genre: station.genre,
			order: maxRow.max + 1,
			enabled: true,
		};
	}

	updateStation(id: number, patch: { name?: string; url?: string; homepage?: string | null; genre?: string | null; enabled?: boolean }): void {
		const sets: string[] = [];
		const values: (string | number | null)[] = [];
		if (patch.name !== undefined) {
			sets.push('name = ?');
			values.push(patch.name);
		}
		if (patch.url !== undefined) {
			sets.push('url = ?');
			values.push(patch.url);
		}
		if (patch.homepage !== undefined) {
			sets.push('homepage = ?');
			values.push(patch.homepage);
		}
		if (patch.genre !== undefined) {
			sets.push('genre = ?');
			values.push(patch.genre);
		}
		if (patch.enabled !== undefined) {
			sets.push('enabled = ?');
			values.push(patch.enabled ? 1 : 0);
		}
		if (sets.length === 0) return;
		this.db.prepare(`UPDATE radio_stations SET ${sets.join(', ')} WHERE id = ?`).run(...values, id);
	}

	deleteStation(id: number): void {
		this.db.prepare('DELETE FROM radio_stations WHERE id = ?').run(id);
	}

	/** Reorder stations; ids in the new order. */
	reorderStations(orderedIds: number[]): void {
		this.db.tx(() => {
			const update = this.db.prepare('UPDATE radio_stations SET sort_order = ? WHERE id = ?');
			orderedIds.forEach((id, i) => update.run(i, id));
		});
	}
}
