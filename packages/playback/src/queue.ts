import type { QueueItem, TrackMeta } from '@cadence/shared';
import type { ConfigManager, EventBus, RuntimeStore } from '@cadence/core';
import { logger } from '@cadence/core';

export interface AddBy {
	name: string;
	uid?: string;
	username?: string;
	origin: 'ts3' | 'web' | 'system';
}

export class QueueError extends Error {
	constructor(
		public code: 'QUEUE_FULL' | 'USER_LIMIT' | 'DUPLICATE' | 'BAD_POSITION' | 'EMPTY',
		message: string,
	) {
		super(message);
		this.name = 'QueueError';
	}
}

let seq = 0;
export function newQueueItemId(): string {
	seq += 1;
	return `q${Date.now().toString(36)}${seq.toString(36)}`;
}

/**
 * The upcoming-track queue. The currently playing item is NOT in `items`
 * (the playback controller owns it). Both chat commands and the dashboard
 * go through this class, so state is shared by construction.
 */
export class QueueManager {
	private items: QueueItem[] = [];
	private readonly log = logger.component('queue');

	constructor(private config: ConfigManager, private events: EventBus, private store: RuntimeStore) {}

	get list(): readonly QueueItem[] {
		return this.items;
	}

	get length(): number {
		return this.items.length;
	}

	totalSec(): number {
		return this.items.reduce((sum, i) => sum + (i.track.durationSec ?? 0), 0);
	}

	userPendingCount(user: { uid?: string; username?: string; origin: string }): number {
		if (user.origin === 'web' && user.username) {
			return this.items.filter((i) => i.addedBy.username === user.username && i.addedBy.origin === 'web').length;
		}
		if (user.uid) {
			return this.items.filter((i) => i.addedBy.uid === user.uid && i.addedBy.origin === 'ts3').length;
		}
		return this.items.length;
	}

	/** Add to the end of the queue (or at position for `playnext`). */
	add(track: TrackMeta, by: AddBy, position?: number): QueueItem {
		const settings = this.config.get().queue;
		if (this.items.length >= settings.maxSize) {
			throw new QueueError('QUEUE_FULL', `Queue is full (${settings.maxSize} tracks)`);
		}
		if (settings.perUserLimit > 0) {
			const pending = this.userPendingCount({ ...by, origin: by.origin });
			if (pending >= settings.perUserLimit) {
				throw new QueueError(
					'USER_LIMIT',
					`You already have ${pending} queued tracks (limit ${settings.perUserLimit})`,
				);
			}
		}
		if (settings.duplicates === 'reject' && this.isDuplicate(track)) {
			throw new QueueError('DUPLICATE', `${track.title} is already queued`);
		}
		const item: QueueItem = {
			id: newQueueItemId(),
			track,
			addedAt: Date.now(),
			addedBy: { name: by.name, uid: by.uid, username: by.username, origin: by.origin },
		};
		if (position !== undefined && position >= 1 && position <= this.items.length + 1) {
			this.items.splice(position - 1, 0, item);
		} else {
			this.items.push(item);
		}
		this.log.info(`Queued "${track.title}" (${this.items.length} total) by ${by.name}`);
		this.changed();
		return item;
	}

	private isDuplicate(track: TrackMeta): boolean {
		const key = track.providerTrackId ?? track.originalUrl;
		return this.items.some((i) => {
			const existing = i.track.providerTrackId ?? i.track.originalUrl;
			return existing === key;
		});
	}

	/** Remove by 1-based position. Returns the removed item. */
	remove(position: number): QueueItem {
		const item = this.items[position - 1];
		if (!item) throw new QueueError('BAD_POSITION', `There is no track at position ${position}`);
		this.items.splice(position - 1, 1);
		this.changed();
		return item;
	}

	removeById(id: string): QueueItem | null {
		const idx = this.items.findIndex((i) => i.id === id);
		if (idx === -1) return null;
		const [removed] = this.items.splice(idx, 1);
		this.changed();
		return removed ?? null;
	}

	/** Move a track (1-based from → 1-based to). */
	move(from: number, to: number): void {
		if (from < 1 || from > this.items.length) throw new QueueError('BAD_POSITION', `No track at position ${from}`);
		if (to < 1 || to > this.items.length) throw new QueueError('BAD_POSITION', `Cannot move to position ${to}`);
		const [item] = this.items.splice(from - 1, 1);
		if (!item) return;
		this.items.splice(to - 1, 0, item);
		this.changed();
	}

	/** Insert an already-built item at a 1-based position (restore). */
	insertItem(item: QueueItem, position: number): void {
		this.items.splice(Math.max(0, Math.min(position - 1, this.items.length)), 0, item);
		this.changed();
	}

	clear(by?: string): void {
		this.items = [];
		this.log.info(`Queue cleared${by ? ` by ${by}` : ''}`);
		this.changed();
	}

	shuffle(): void {
		for (let i = this.items.length - 1; i > 0; i -= 1) {
			const j = Math.floor(Math.random() * (i + 1));
			const a = this.items[i]!;
			const b = this.items[j]!;
			this.items[i] = b;
			this.items[j] = a;
		}
		this.changed();
	}

	/** Pop the next item (or null when empty). */
	takeNext(): QueueItem | null {
		const next = this.items.shift() ?? null;
		if (next) this.changed();
		return next;
	}

	peekNext(): QueueItem | null {
		return this.items[0] ?? null;
	}

	/** Restore items without triggering add checks (used on startup). */
	restore(items: QueueItem[]): void {
		this.items = [...items];
		this.changed();
	}

	private changed(): void {
		// Persistence happens through the controller's snapshot cycle
		// (it also stores the current item + position).
		this.events.emit('queue:changed', { items: this.items, totalSec: this.totalSec() });
	}

	snapshot(): QueueItem[] {
		return [...this.items];
	}
}
