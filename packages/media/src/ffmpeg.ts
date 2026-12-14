import { spawn, type ChildProcess } from 'node:child_process';
import { Writable, Readable } from 'node:stream';
import { EventEmitter } from 'node:events';
import type { ProxyManager } from './proxy.js';
import { IcyDemuxer, readIcyHeaders } from './icy.js';
import { MediaError } from './errors.js';
import { logger } from '@cadence/core';

export interface AudioInput {
	/** URL to fetch through the media proxy. */
	url?: string;
	/** Local file path (tests, uploads). */
	filePath?: string;
	/** Extra request headers for the stream URL. */
	headers?: Record<string, string>;
	/** Start position (seconds). */
	seekSec?: number;
	/** Continuous stream (radio, HLS). */
	isStream?: boolean;
	/** Parse ICY metadata (radio). */
	parseIcy?: boolean;
}

export interface AudioPipelineOptions {
	ffmpegPath: string;
	sampleRate: number;
	channels: number;
	loudnessNormalization: boolean;
	loudnessTargetLUFS: number;
	proxy: ProxyManager;
	/** Volume gain multiplier applied to PCM in Node (1.0 = unchanged). */
	gain: number;
}

/**
 * One FFmpeg decode pipeline: input (proxied network stream or file) →
 * s16le PCM on stdout. Pacing is handled downstream by the sidecar buffer;
 * pause() simply stops consuming (backpressure halts decode + download).
 */
export class AudioPipeline extends EventEmitter {
	private proc: ChildProcess | null = null;
	private paused = false;
	private startedAt = 0;
	private ended = false;
	private aborted = false;
	private pcmBytes = 0;
	private inputAbort: AbortController | null = null;
	private nodeBody: Readable | null = null;
	private icxDemuxer: IcyDemuxer | null = null;
	private readonly log = logger.component('ffmpeg');

	constructor(
		private input: AudioInput,
		private opts: AudioPipelineOptions,
	) {
		super();
	}

	get isPaused(): boolean {
		return this.paused;
	}

	get elapsedMs(): number {
		return this.startedAt === 0 ? 0 : Date.now() - this.startedAt;
	}

	get bytesDecoded(): number {
		return this.pcmBytes;
	}

	/** Start decoding; emits 'data' (Buffer), 'metadata' (string, ICY), 'end', 'error'. */
	async start(): Promise<void> {
		this.startedAt = Date.now();
		const filters = this.buildFilters();
		const args: string[] = ['-hide_banner', '-loglevel', 'error'];
		if (this.input.seekSec && this.input.seekSec > 0 && !this.input.isStream) {
			args.push('-ss', String(this.input.seekSec));
		}
		if (this.input.url) {
			args.push('-i', 'pipe:0');
		} else if (this.input.filePath) {
			args.push('-i', this.input.filePath);
		} else {
			throw new MediaError('INVALID_URL', 'Audio input has neither url nor filePath');
		}
		if (filters.length > 0) args.push('-af', filters.join(','));
		args.push(
			'-f', 's16le',
			'-acodec', 'pcm_s16le',
			'-ac', String(this.opts.channels),
			'-ar', String(this.opts.sampleRate),
			'pipe:1',
		);
		this.proc = spawn(this.opts.ffmpegPath, args, { stdio: ['pipe', 'pipe', 'pipe'] });
		const proc = this.proc;
		proc.stdout!.setEncoding('binary');
		let stderr = '';
		proc.stderr!.setEncoding('utf8');
		proc.stderr!.on('data', (c: string) => {
			stderr += c.slice(0, 2000);
		});
		proc.on('error', (err) => this.finish(new MediaError('EXTRACTION_FAILED', `Failed to run FFmpeg: ${err.message}`)));
		proc.on('close', (code) => {
			if (this.aborted) {
				this.finish();
			} else if (code === 0) {
				this.finish();
			} else {
				this.finish(new MediaError('EXTRACTION_FAILED', `FFmpeg failed (exit ${code}): ${stderr.slice(-300)}`));
			}
		});
		// PCM output.
		proc.stdout!.on('data', (chunk: Buffer) => {
			if (this.ended) return;
			this.pcmBytes += chunk.length;
			const out = this.opts.gain === 1 ? chunk : applyGain(chunk, this.opts.gain);
			this.emit('data', out);
		});

		// Input feeding.
		if (this.input.url) {
			await this.startNetworkInput();
		}
	}

	/**
	 * Fetch the stream URL through the media proxy and pipe it into FFmpeg
	 * stdin. Backpressure: Node pauses the response when FFmpeg stops
	 * reading stdin (paused playback).
	 */
	private async startNetworkInput(): Promise<void> {
		const url = this.input.url!;
		this.inputAbort = new AbortController();
		let response;
		try {
			response = await this.opts.proxy.fetch(url, {
				source: 'audio',
				headers: {
					...(this.input.parseIcy ? { 'Icy-MetaData': '1' } : {}),
					...this.input.headers,
					'User-Agent': 'Mozilla/5.0 (X11; Linux x86_64) Cadence/0.1',
				},
				timeoutMs: 20_000,
			});
		} catch (err) {
			this.finish(err instanceof MediaError ? err : new MediaError('NETWORK', String(err)));
			return;
		}
		if (!response.body) {
			this.finish(new MediaError('NETWORK', 'Empty stream response'));
			return;
		}
		this.emit('inputStarted', {
			contentType: response.headers.get('content-type') ?? '',
			icy: readIcyHeaders(response.headers),
		});
		const stdin = this.proc?.stdin;
		if (!stdin || stdin.destroyed) {
			void response.body.cancel().catch(() => {});
			return;
		}
		// The undici body is a WHATWG ReadableStream — wrap it for piping.
		const webBody = response.body as unknown as import('node:stream/web').ReadableStream;
		const nodeBody = Readable.fromWeb(webBody);
		this.nodeBody = nodeBody;
		let source: Readable = nodeBody;
		if (this.input.parseIcy) {
			const demux = new IcyDemuxer(readIcyHeaders(response.headers).metaInt);
			demux.on('metadata', (title: string) => this.emit('metadata', title));
			nodeBody.pipe(demux);
			source = demux;
			this.icxDemuxer = demux;
		}
		source.on('error', (err: Error) => {
			if (!this.ended) {
				this.finish(new MediaError('NETWORK', `Stream error: ${err.message}`));
			}
		});
		const finishStdin = () => {
			if (!stdin.destroyed) stdin.end();
		};
		source.on('end', finishStdin);
		source.on('close', finishStdin);
		// Bridge with backpressure: when playback pauses, the PCM consumer
		// stops reading FFmpeg stdout → FFmpeg blocks → stops reading stdin →
		// stdin's OS buffer fills → this write waits on 'drain'. Pausing thus
		// halts the download automatically.
		source.pipe(
			new Writable({
				write: (chunk, _enc, cb) => {
					if (stdin.destroyed) {
						cb();
						return;
					}
					if (stdin.write(chunk)) {
						cb();
						return;
					}
					stdin.once('drain', () => cb());
				},
				destroy: (err, cb) => {
					this.inputAbort?.abort();
					cb(err);
				},
			}),
		);
	}

	private buildFilters(): string[] {
		const filters: string[] = [];
		if (this.opts.loudnessNormalization) {
			filters.push(`loudnorm=I=${this.opts.loudnessTargetLUFS}:TP=-1.5:LRA=11`);
		}
		// Sample rate + channels are handled by output flags.
		return filters;
	}

	/** Update the gain multiplier live (applied to subsequent PCM). */
	setGain(gain: number): void {
		this.opts.gain = gain;
	}

	pause(): void {
		this.paused = true;
		this.proc?.stdout?.pause();
	}

	resume(): void {
		this.paused = false;
		this.proc?.stdout?.resume();
	}

	/** Hard stop (silently — no 'error' event). */
	stop(): void {
		if (this.ended) return;
		this.aborted = true;
		this.inputAbort?.abort();
		this.nodeBody?.destroy();
		this.icxDemuxer?.destroy();
		try {
			this.proc?.stdin?.end();
		} catch {
			/* ignore */
		}
		this.proc?.kill('SIGKILL');
		this.finish();
	}

	private finish(err?: MediaError): void {
		if (this.ended) return;
		this.ended = true;
		if (err) {
			this.log.warn(`Pipeline failed: ${err.message}`);
			this.emit('error', err);
		} else {
			this.emit('end');
		}
		this.proc?.removeAllListeners();
		this.proc?.stdout?.removeAllListeners();
	}
}

/** Multiply s16le PCM by a gain in place-safe buffer. */
export function applyGain(chunk: Buffer, gain: number): Buffer {
	const out = Buffer.from(chunk);
	const clamped = Math.max(0, Math.min(4, gain));
	for (let i = 0; i + 1 < out.length; i += 2) {
		const sample = out.readInt16LE(i);
		let scaled = Math.round(sample * clamped);
		if (scaled > 32767) scaled = 32767;
		else if (scaled < -32768) scaled = -32768;
		out.writeInt16LE(scaled, i);
	}
	return out;
}
