type Handler = (payload: unknown) => void;

/**
 * Minimal typed-enough event bus. Channels are stable strings documented
 * here; payloads are cast at subscription sites.
 *
 * Channels:
 *  ts3:connected, ts3:disconnected, ts3:textMessage, ts3:clients, ts3:channels,
 *  playback:started, playback:ended, playback:status, playback:volume,
 *  playback:repeat, playback:shuffle, playback:radioTitle,
 *  queue:changed, history:changed,
 *  settings:changed, proxy:status, activity, stats
 */
export class EventBus {
	private handlers = new Map<string, Set<Handler>>();

	on(channel: string, handler: Handler): () => void {
		let set = this.handlers.get(channel);
		if (!set) {
			set = new Set();
			this.handlers.set(channel, set);
		}
		set.add(handler);
		return () => set?.delete(handler);
	}

	once(channel: string, handler: Handler): void {
		const off = this.on(channel, (payload) => {
			off();
			handler(payload);
		});
	}

	emit(channel: string, payload?: unknown): void {
		const set = this.handlers.get(channel);
		if (!set) return;
		for (const handler of [...set]) {
			try {
				handler(payload);
			} catch (err) {
				// A broken subscriber must not break the emitter.
				// eslint-disable-next-line no-console
				console.error(`[events] handler for ${channel} failed`, err);
			}
		}
	}

	waitFor(channel: string, timeoutMs: number, predicate?: (payload: unknown) => boolean): Promise<unknown> {
		return new Promise((resolve, reject) => {
			const timer = setTimeout(() => {
				off();
				reject(new Error(`Timed out waiting for ${channel}`));
			}, timeoutMs);
			const off = this.on(channel, (payload) => {
				if (predicate && !predicate(payload)) return;
				clearTimeout(timer);
				off();
				resolve(payload);
			});
		});
	}
}
