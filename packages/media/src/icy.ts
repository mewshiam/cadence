import { Transform } from 'node:stream';
import { EventEmitter } from 'node:events';

/**
 * ICY (Shoutcast/Icecast) metadata demuxer. Sits between the HTTP response
 * and FFmpeg: audio bytes pass through; in-band StreamTitle metadata is
 * parsed and emitted.
 */
export class IcyDemuxer extends Transform {
	/** Latest parsed StreamTitle (also emitted as 'metadata'). */
	lastTitle = '';
	private metaInt = 0;
	private buffer: Buffer | null = null;

	constructor(metaInt: number | undefined) {
		super();
		this.metaInt = metaInt ?? 0;
		if (this.metaInt > 0) {
			this.buffer = Buffer.alloc(0);
		}
	}

	emitMetadata(title: string): void {
		this.lastTitle = title;
		this.emit('metadata', title);
	}

	override _transform(chunk: Buffer, _enc: string, cb: (err?: Error | null, data?: Buffer) => void): void {
		if (!this.buffer) {
			cb(null, chunk);
			return;
		}
		this.buffer = Buffer.concat([this.buffer, chunk]);
		try {
			while (this.buffer && this.buffer.length >= this.metaInt + 1) {
				const audio = this.buffer.subarray(0, this.metaInt);
				const metaLen = this.buffer[this.metaInt]! * 16;
				if (this.buffer.length < this.metaInt + 1 + metaLen) break;
				const meta = this.buffer.subarray(this.metaInt + 1, this.metaInt + 1 + metaLen);
				this.buffer = this.buffer.subarray(this.metaInt + 1 + metaLen);
				const title = parseIcyTitle(meta);
				if (title && title !== this.lastTitle) this.emitMetadata(title);
				if (audio.length > 0) this.push(audio);
				if (this.buffer.length < this.metaInt + 1) break;
			}
			cb(null);
		} catch (err) {
			cb(err instanceof Error ? err : new Error(String(err)));
		}
	}
}

/** Parse `StreamTitle='...';` (and friends) out of an ICY metadata block. */
export function parseIcyTitle(meta: Buffer): string {
	try {
		const text = meta.toString('latin1');
		const match = /StreamTitle='((?:\\'|[^'])*)'/.exec(text);
		if (match && match[1]) return match[1].trim();
	} catch {
		/* ignore */
	}
	return '';
}

/** Read ICY response headers: icy-name, icy-genre, icy-url, icy-metaint. */
export function readIcyHeaders(headers: Headers): {
	name?: string;
	genre?: string;
	url?: string;
	metaInt?: number;
} {
	const out: { name?: string; genre?: string; url?: string; metaInt?: number } = {};
	const name = headers.get('icy-name');
	if (name) out.name = name.trim();
	const genre = headers.get('icy-genre');
	if (genre) out.genre = genre.trim();
	const url = headers.get('icy-url');
	if (url) out.url = url.trim();
	const metaint = headers.get('icy-metaint');
	if (metaint && /^\d+$/.test(metaint)) out.metaInt = Number(metaint);
	return out;
}
