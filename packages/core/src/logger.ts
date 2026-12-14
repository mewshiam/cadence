export type LogLevel = 'debug' | 'info' | 'warn' | 'error';

import { createWriteStream } from 'node:fs';
import type { WriteStream } from 'node:fs';

export interface LogEntry {
	ts: number;
	level: LogLevel;
	component: string;
	msg: string;
	data?: Record<string, unknown>;
}

const LEVEL_ORDER: Record<LogLevel, number> = { debug: 10, info: 20, warn: 30, error: 40 };

const SECRET_KEY_RE = /(password|passwd|secret|token|cookie|authorization|identity|credential|apikey|api_key)/i;
const URL_CREDENTIALS_RE = /([a-z][a-z0-9+.-]*:\/\/)([^/@\s:]+):([^@\s/]+)@/gi;

/** Redact sensitive substrings in arbitrary values (deep, for JSON logging). */
export function redact(value: unknown, depth = 0): unknown {
	if (depth > 6) return '[depth]';
	if (value === null || value === undefined) return value;
	if (typeof value === 'string') {
		if (value.length > 4096) return `${value.slice(0, 4096)}…`;
		return value.replace(URL_CREDENTIALS_RE, '$1***:***@');
	}
	if (typeof value === 'number' || typeof value === 'boolean') return value;
	if (Array.isArray(value)) return value.slice(0, 50).map((v) => redact(v, depth + 1));
	if (typeof value === 'object') {
		const out: Record<string, unknown> = {};
		for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
			out[k] = SECRET_KEY_RE.test(k) ? '***' : redact(v, depth + 1);
		}
		return out;
	}
	return String(value);
}

export class Logger {
	private minLevel: LogLevel = 'info';
	private ring: LogEntry[] = [];
	private readonly ringSize = 2000;
	private fileStream: WriteStream | null = null;

	setLevel(level: LogLevel): void {
		this.minLevel = level;
	}

	setFile(path: string): void {
		// File logging is best-effort; console/stdout always works.
		const stream = createWriteStream(path, { flags: 'a' });
		stream.on('error', () => {
			this.fileStream = null;
		});
		this.fileStream = stream;
	}

	log(level: LogLevel, component: string, msg: string, data?: Record<string, unknown>): void {
		if (LEVEL_ORDER[level] < LEVEL_ORDER[this.minLevel]) return;
		const entry: LogEntry = {
			ts: Date.now(),
			level,
			component,
			msg,
			data: data === undefined ? undefined : (redact(data) as Record<string, unknown>),
		};
		this.ring.push(entry);
		if (this.ring.length > this.ringSize) this.ring.shift();
		const line = JSON.stringify(entry);
		// eslint-disable-next-line no-console
		console.log(line);
		this.fileStream?.write(`${line}\n`);
	}	component(name: string) {
		return {
			debug: (msg: string, data?: Record<string, unknown>) => this.log('debug', name, msg, data),
			info: (msg: string, data?: Record<string, unknown>) => this.log('info', name, msg, data),
			warn: (msg: string, data?: Record<string, unknown>) => this.log('warn', name, msg, data),
			error: (msg: string, data?: Record<string, unknown>) => this.log('error', name, msg, data),
		};
	}

	/** Recent entries for the dashboard log view. */
	tail(opts: { levels?: LogLevel[]; components?: string[]; limit?: number; search?: string }): LogEntry[] {
		let entries = this.ring;
		if (opts.levels?.length) {
			const allow = new Set(opts.levels);
			entries = entries.filter((e) => allow.has(e.level));
		}
		if (opts.components?.length) {
			const allow = new Set(opts.components);
			entries = entries.filter((e) => allow.has(e.component));
		}
		if (opts.search) {
			const q = opts.search.toLowerCase();
			entries = entries.filter((e) => e.msg.toLowerCase().includes(q) || JSON.stringify(e.data).toLowerCase().includes(q));
		}
		return entries.slice(-(opts.limit ?? 200));
	}

	close(): void {
		this.fileStream?.end();
		this.fileStream = null;
	}
}

/** Process-wide logger singleton (deliberately the only global). */
export const logger = new Logger();
