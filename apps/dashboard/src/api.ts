import type { RealtimeEvent, StateSnapshot } from '@cadence/shared';

/** JSON API client with session cookie auth. */
export async function api<T>(path: string, init?: RequestInit): Promise<T> {
	const res = await fetch(path, {
		credentials: 'same-origin',
		headers: {
			'content-type': 'application/json',
			'x-requested-with': 'cadence',
		},
		...init,
	});
	if (res.status === 401) {
		window.dispatchEvent(new CustomEvent('cadence:unauthorized'));
	}
	const text = await res.text();
	const body = text.length > 0 ? (JSON.parse(text) as unknown) : {};
	if (!res.ok) {
		const message = (body as { error?: string }).error ?? `Request failed (${res.status})`;
		throw new Error(message);
	}
	return body as T;
}

export function post<T>(path: string, body?: unknown): Promise<T> {
	return api<T>(path, { method: 'POST', body: JSON.stringify(body ?? {}) });
}

export function put<T>(path: string, body?: unknown): Promise<T> {
	return api<T>(path, { method: 'PUT', body: JSON.stringify(body ?? {}) });
}

export function patch<T>(path: string, body?: unknown): Promise<T> {
	return api<T>(path, { method: 'PATCH', body: JSON.stringify(body ?? {}) });
}

export function del<T>(path: string): Promise<T> {
	return api<T>(path, { method: 'DELETE' });
}

/** Realtime WebSocket with auto-reconnect. */
export function connectRealtime(onEvent: (frame: RealtimeEvent) => void, onOpen?: () => void): () => void {
	let ws: WebSocket | null = null;
	let closed = false;
	let retry = 0;
	const protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
	const open = () => {
		if (closed) return;
		ws = new WebSocket(`${protocol}//${location.host}/ws`);
		ws.onopen = () => {
			retry = 0;
			onOpen?.();
		};
		ws.onmessage = (ev) => {
			try {
				onEvent(JSON.parse(ev.data as string) as RealtimeEvent);
			} catch {
				/* ignore */
			}
		};
		ws.onclose = () => {
			if (closed) return;
			retry += 1;
			setTimeout(open, Math.min(500 * 2 ** retry, 10_000));
		};
		ws.onerror = () => ws?.close();
	};
	open();
	return () => {
		closed = true;
		ws?.close();
	};
}

export function formatDuration(sec: number | undefined | null): string {
	if (sec === undefined || sec === null || !Number.isFinite(sec)) return '–:––';
	const s = Math.max(0, Math.floor(sec));
	const h = Math.floor(s / 3600);
	const m = Math.floor((s % 3600) / 60);
	const r = s % 60;
	if (h > 0) return `${h}:${String(m).padStart(2, '0')}:${String(r).padStart(2, '0')}`;
	return `${m}:${String(r).padStart(2, '0')}`;
}

export function formatTime(ts: number): string {
	return new Date(ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
}

export function formatBytes(mb: number): string {
	return `${mb.toFixed(0)} MB`;
}

export type { StateSnapshot, RealtimeEvent };
