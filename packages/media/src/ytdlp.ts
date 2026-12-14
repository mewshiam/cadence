import { spawn } from 'node:child_process';
import { MediaError } from './errors.js';
import { redactUrl } from './ssrf.js';
import type { ProxyManager } from './proxy.js';
import { logger } from '@cadence/core';
import type { ResolvedTrack, TrackMeta } from '@cadence/shared';

export type YtDlpTrack = ResolvedTrack;

export interface YtDlpOptions {
	binary: string;
	proxyManager: ProxyManager;
	resolveTimeoutMs: number;
	retries: number;
	cacheDir?: string;
}

/**
 * yt-dlp subprocess wrapper. All network access by yt-dlp goes through the
 * proxy configured for the "ytdlp" media source (default: the global media
 * proxy). Used for metadata/stream-URL resolution only — the actual bytes
 * are downloaded by the Cadence media plane (ProxyManager.fetch).
 */
export class YtDlp {
	private readonly log = logger.component('ytdlp');

	constructor(private opts: YtDlpOptions) {}

	private baseArgs(): string[] {
		const args = [
			'--no-warnings',
			'--no-progress',
			'--no-call-home',
			'--socket-timeout',
			'15',
			'--retries',
			String(this.opts.retries),
			'--no-check-certificates',
		];
		if (this.opts.cacheDir) args.push('--cache-dir', this.opts.cacheDir);
		const proxy = this.opts.proxyManager.proxyArgForYtDlp();
		if (proxy) args.push('--proxy', proxy);
		return args;
	}

	/** Resolve a single media item to metadata + direct stream URL. */
	async resolve(url: string): Promise<YtDlpTrack> {
		const out = await this.runJson([
			'--no-playlist',
			'--format',
			'bestaudio/best',
			url,
		]);
		return trackFromJson(out, url);
	}

	/**
	 * Resolve a playlist/album: returns entries with per-entry direct URLs
	 * resolved lazily by the playback engine (so playlist imports are fast).
	 */
	async resolvePlaylist(url: string): Promise<YtDlpTrack[]> {
		const out = await this.runJson(['--yes-playlist', '--flat-playlist', url], true);
		const entries = Array.isArray(out) ? out : out.entries;
		if (!Array.isArray(entries)) {
			throw new MediaError('NOT_FOUND', 'No playlist entries found');
		}
		return entries
			.filter((e: Record<string, unknown>) => e && (e.url || e.id))
			.map((e: Record<string, unknown>) => flatEntryToTrack(e, url));
	}

	async search(extractor: 'ytsearch' | 'scsearch', query: string, limit: number): Promise<YtDlpTrack[]> {
		const out = await this.runJson([`${extractor}${limit}:${query}`], true);
		const entries = Array.isArray(out) ? out : out.entries;
		if (!Array.isArray(entries)) return [];
		return entries.filter((e) => e && (e.url || e.id)).map((e) => flatEntryToTrack(e, ''));
	}

	private async runJson(args: string[], expectEntries = false): Promise<Record<string, unknown>> {
		const full = [...this.baseArgs(), '--dump-single-json', ...args];
		const json = await this.exec(full, expectEntries);
		try {
			return JSON.parse(json) as Record<string, unknown>;
		} catch {
			throw new MediaError('EXTRACTION_FAILED', 'yt-dlp returned unparseable output');
		}
	}

	private exec(args: string[], allowMultiple = false): Promise<string> {
		return new Promise<string>((resolve, reject) => {
			const child = spawn(this.opts.binary, args, {
				env: this.sanitizedEnv(),
				stdio: ['ignore', 'pipe', 'pipe'],
			});
			let stdout = '';
			let stderr = '';
			let done = false;
			const timer = setTimeout(() => {
				if (done) return;
				done = true;
				child.kill('SIGKILL');
				reject(new MediaError('TIMEOUT', `yt-dlp timed out after ${this.opts.resolveTimeoutMs} ms`));
			}, this.opts.resolveTimeoutMs);
			child.stdout.setEncoding('utf8');
			child.stdout.on('data', (c: string) => {
				stdout += c;
				if (stdout.length > 64 * 1024 * 1024) child.kill('SIGKILL');
			});
			child.stderr.setEncoding('utf8');
			child.stderr.on('data', (c: string) => {
				stderr += c;
			});
			child.on('error', (err) => {
				if (done) return;
				done = true;
				clearTimeout(timer);
				reject(new MediaError('EXTRACTION_FAILED', `Failed to run yt-dlp: ${err.message}`));
			});
			child.on('close', (code) => {
				if (done) return;
				done = true;
				clearTimeout(timer);
				if (code === 0 && stdout.trim().length > 0) {
					resolve(stdout);
					return;
				}
				reject(classifyYtDlpError(stderr, stdout, code));
			});
		});
	}

	/**
	 * yt-dlp inherits our environment minus proxy variables: its proxying is
	 * controlled exclusively through the explicit --proxy argument. The app
	 * process never sets HTTP(S)_PROXY, so this is defense in depth.
	 */
	private sanitizedEnv(): Record<string, string> {
		const env: Record<string, string> = {};
		for (const [k, v] of Object.entries(process.env)) {
			if (v === undefined) continue;
			if (/^(http_proxy|https_proxy|all_proxy|no_proxy|ftp_proxy)$/i.test(k)) continue;
			env[k] = v;
		}
		return env;
	}

	/** One-line description for logs. */
	describe(url: string): string {
		return `yt-dlp ${redactUrl(url)}`;
	}
}

function trackFromJson(json: Record<string, unknown>, originalUrl: string): YtDlpTrack {
	const url = (json.url ?? '') as string;
	if (!url) throw new MediaError('EXTRACTION_FAILED', 'No playable stream found');
	const headers = (json.http_headers ?? undefined) as Record<string, string> | undefined;
	return {
		...metaFromJson(json, originalUrl),
		streamUrl: url,
		streamHeaders: headers,
		streamFormat: (json.ext ?? json.protocol ?? undefined) as string | undefined,
		isStream: json.is_live === true || json.protocol === 'm3u8_native' || json.protocol === 'm3u8' || json.protocol === 'dash',
		resolutionPath: 'original',
	};
}

function metaFromJson(json: Record<string, unknown>, originalUrl: string): TrackMeta {
	return {
		title: (json.title as string) ?? 'Unknown title',
		artist:
			(json.artist as string | undefined) ??
			(json.uploader as string | undefined) ??
			(json.channel as string | undefined),
		durationSec: typeof json.duration === 'number' ? json.duration : undefined,
		thumbnailUrl: (json.thumbnail as string | undefined) ?? undefined,
		provider: providerFromExtractor((json.extractor_key as string) ?? '', (json.webpage_url as string) ?? originalUrl),
		providerTrackId: (json.id as string | undefined) ?? undefined,
		originalUrl: (json.webpage_url as string | undefined) ?? originalUrl,
		isLive: json.is_live === true,
	};
}

function flatEntryToTrack(entry: Record<string, unknown>, playlistUrl: string): YtDlpTrack {
	const id = (entry.id ?? '') as string;
	const entryUrl = (entry.url as string | undefined) ?? (entry.webpage_url as string | undefined) ?? id;
	const provider = providerFromExtractor((entry.extractor_key as string) ?? '', String(entryUrl));
	const isYtFlat = provider === 'youtube' && !String(entryUrl).startsWith('http');
	const streamUrl = isYtFlat ? `https://www.youtube.com/watch?v=${id}` : String(entryUrl);
	return {
		title: (entry.title as string) ?? 'Unknown title',
		artist: (entry.uploader as string | undefined) ?? (entry.channel as string | undefined),
		durationSec: typeof entry.duration === 'number' ? entry.duration : undefined,
		thumbnailUrl:
			(entry.thumbnail as string | undefined) ??
			(id && provider === 'youtube' ? `https://i.ytimg.com/vi/${id}/mqdefault.jpg` : undefined),
		provider,
		providerTrackId: id || undefined,
		originalUrl: String(entryUrl),
		isLive: entry.is_live === true,
		streamUrl,
		// Flat entries need full resolution at play time.
		streamFormat: 'unresolved',
		isStream: false,
		resolutionPath: 'original',
	};
}

export function providerFromExtractor(extractor: string, url: string): string {
	const lower = (extractor || '').toLowerCase();
	if (lower.includes('youtube')) return 'youtube';
	if (lower.includes('soundcloud')) return 'soundcloud';
	const urlLower = (url || '').toLowerCase();
	if (urlLower.includes('youtube.com') || urlLower.includes('youtu.be')) return 'youtube';
	if (urlLower.includes('soundcloud.com')) return 'soundcloud';
	return 'direct';
}

function classifyYtDlpError(stderr: string, stdout: string, code: number | null): MediaError {
	const text = `${stderr}\n${stdout}`.toLowerCase();
	if (text.includes('geo') && text.includes('restrict')) return new MediaError('GEO_BLOCKED', 'Content is not available in this region (proxy exit node)');
	if (text.includes('sign in') || text.includes('confirm you')) return new MediaError('AUTH_REQUIRED', 'Source requires sign-in / bot check (try a different proxy region)');
	if (text.includes('private video')) return new MediaError('AUTH_REQUIRED', 'Video is private');
	if (text.includes('unavailable') || text.includes('removed') || text.includes('404') || text.includes('does not exist')) {
		return new MediaError('NOT_FOUND', 'Track not found');
	}
	if (text.includes('timed out') || text.includes('timeout')) return new MediaError('TIMEOUT', 'Extraction timed out');
	if (text.includes('proxy')) return new MediaError('PROXY_UNAVAILABLE', 'Proxy connection failed during extraction');
	if (text.includes('unable to download') || text.includes('network')) return new MediaError('NETWORK', 'Network error during extraction');
	return new MediaError('EXTRACTION_FAILED', `yt-dlp failed (exit ${code}): ${stderr.split('\n').filter(Boolean).slice(-2).join(' ').slice(0, 300)}`);
}
