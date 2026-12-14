import type { ResolvedTrack, SearchResult } from '@cadence/shared';
import type { YtDlp } from './ytdlp.js';
import type { ProxyManager } from './proxy.js';
import { MediaError } from './errors.js';
import { logger } from '@cadence/core';

export type ResolveResult = ResolvedTrack | ResolvedTrack[];

/** A music source. Providers are interchangeable by design. */
export interface MusicProvider {
	id: string;
	label: string;
	/** Cheap URL pattern check (used by auto-detection). */
	canHandle(url: string): boolean;
	/** Resolve a URL to playable track(s). */
	resolve(url: string): Promise<ResolveResult>;
	/** Search this provider. */
	search(query: string, limit: number): Promise<SearchResult[]>;
}

function toSearchResult(t: ResolvedTrack): SearchResult {
	return {
		title: t.title,
		artist: t.artist,
		durationSec: t.durationSec,
		thumbnailUrl: t.thumbnailUrl,
		provider: t.provider,
		originalUrl: t.originalUrl,
		isLive: t.isLive,
		handle: t.streamUrl,
	};
}

/** yt-dlp-backed provider (YouTube). */
export class YtDlpProvider implements MusicProvider {
	constructor(
		public id: string,
		public label: string,
		private hosts: string[],
		private ytdlp: YtDlp,
		private searchExtractor: 'ytsearch' | 'scsearch',
	) {}

	canHandle(url: string): boolean {
		try {
			const host = new URL(url).hostname.toLowerCase();
			return this.hosts.some((h) => host === h || host.endsWith(`.${h}`));
		} catch {
			return false;
		}
	}

	async resolve(url: string): Promise<ResolveResult> {
		// Playlists/mixes/albums expand into multiple entries.
		if (/[?&]list=|\/sets?\//i.test(url)) {
			try {
				return await this.ytdlp.resolvePlaylist(url);
			} catch (err) {
				// Not actually a playlist (e.g. video in a list param) — fall
				// through to single resolution.
				if (!(err instanceof MediaError) || err.code !== 'NOT_FOUND') {
					const single = await this.ytdlp.resolve(url);
					return single;
				}
				throw err;
			}
		}
		return this.ytdlp.resolve(url);
	}

	async search(query: string, limit: number): Promise<SearchResult[]> {
		const results = await this.ytdlp.search(this.searchExtractor, query, limit);
		return results.map(toSearchResult);
	}
}

/**
 * Direct audio URLs: content-type sniffing decides between a direct stream
 * and a full yt-dlp generic extraction (thousands of sites). All requests
 * go through the media proxy.
 */
export class DirectProvider implements MusicProvider {
	id = 'direct';
	label = 'Direct URL';

	constructor(private proxy: ProxyManager, private ytdlp: YtDlp) {}

	canHandle(url: string): boolean {
		try {
			const u = new URL(url);
			return u.protocol === 'http:' || u.protocol === 'https:';
		} catch {
			return false;
		}
	}

	async resolve(url: string): Promise<ResolveResult> {
		const res = await this.proxy.fetch(url, {
			method: 'GET',
			source: 'direct',
			headers: { Range: 'bytes=0-0' },
		});
		// Consume what we requested.
		void res.body?.cancel().catch(() => {});
		const contentType = res.headers.get('content-type') ?? '';
		if (/^(audio|video)\//i.test(contentType) || contentType.includes('ogg') || contentType.includes('mpegurl')) {
			return {
				title: decodeURIComponent(new URL(url).pathname.split('/').pop() || 'Direct stream').replace(
					/\.[a-z0-9]{2,4}$/i,
					'',
				),
				provider: 'direct',
				originalUrl: url,
				isLive: contentType.includes('mpegurl'),
				streamUrl: url,
				streamHeaders: { ...(res.headers.get('content-range') ? { Range: 'bytes=0-' } : {}) },
				isStream: contentType.includes('mpegurl') || !res.headers.get('content-length'),
				resolutionPath: 'original',
			};
		}
		// HTML page or unknown — let yt-dlp's generic extractor handle it.
		return this.ytdlp.resolve(url);
	}

	async search(): Promise<SearchResult[]> {
		return [];
	}
}

/**
 * Internet radio: stream endpoints with ICY now-playing metadata.
 * m3u/pls files are expanded to their first stream URL.
 */
export class RadioProvider implements MusicProvider {
	id = 'radio';
	label = 'Internet radio';

	constructor(private proxy: ProxyManager, private direct: DirectProvider) {}

	canHandle(url: string): boolean {
		return /\.(m3u8?|pls|asx)(\?|#|$)/i.test(url);
	}

	async resolve(url: string): Promise<ResolveResult> {
		const streamUrl = await this.expandPlaylist(url);
		const res = await this.proxy.fetch(streamUrl, { method: 'GET', source: 'radio', headers: { Range: 'bytes=0-0' } });
		void res.body?.cancel().catch(() => {});
		const contentType = res.headers.get('content-type') ?? '';
		const icyName = res.headers.get('icy-name');
		if (!/^(audio|video|application\/ogg|application\/x-mpegurl)/i.test(contentType) && !icyName) {
			throw new MediaError('NOT_FOUND', `URL is not a radio stream (content-type ${contentType || 'unknown'})`);
		}
		const name = icyName || new URL(streamUrl).hostname;
		return {
			title: name,
			artist: 'Radio stream',
			provider: 'radio',
			originalUrl: url,
			isLive: true,
			streamUrl,
			isStream: true,
			resolutionPath: 'original',
		};
	}

	async search(): Promise<SearchResult[]> {
		return [];
	}

	/** Expand .m3u/.pls/.asx to the first http(s) stream entry. */
	private async expandPlaylist(url: string): Promise<string> {
		if (!this.canHandle(url)) return url;
		const res = await this.proxy.fetch(url, { source: 'radio', timeoutMs: 15_000 });
		const text = (await res.text()).slice(0, 64 * 1024);
		const lines = text.split('\n').map((l) => l.trim());
		const candidates = lines.filter((l) => /^https?:\/\//i.test(l) && !/\.(png|jpg|jpeg|gif)$/i.test(l));
		const first = candidates[0];
		if (!first) throw new MediaError('NOT_FOUND', 'No stream URL found in playlist file');
		return first;
	}
}

/**
 * Spotify: metadata + search only. We never claim native Spotify audio —
 * links resolve to their title/artist, then the fallback engine finds a
 * playable track on the enabled providers.
 */
export class SpotifyMetadataProvider implements MusicProvider {
	id = 'spotify';
	label = 'Spotify (metadata)';

	constructor(private proxy: ProxyManager) {}

	canHandle(url: string): boolean {
		return /(^|\.)open\.spotify\.com\//i.test(url) || /spotify:/i.test(url);
	}

	async resolve(url: string): Promise<ResolveResult> {
		const oembed = await this.fetchOembed(url);
		const title = oembed.title ?? 'Spotify track';
		const artist = oembed.artist_name;
		// Metadata only: the resolver searches playable providers for this
		// title/artist (honest — no native Spotify audio).
		return {
			title,
			...(artist ? { artist } : {}),
			...(oembed.thumbnail_url ? { thumbnailUrl: oembed.thumbnail_url } : {}),
			provider: 'spotify',
			originalUrl: url,
			streamUrl: '',
			streamFormat: 'search',
			resolutionPath: 'original',
		};
	}

	async search(): Promise<SearchResult[]> {
		return [];
	}

	private async fetchOembed(url: string): Promise<{ title?: string; artist_name?: string; thumbnail_url?: string }> {
		const res = await this.proxy.fetch(`https://open.spotify.com/oembed?url=${encodeURIComponent(url)}`, {
			source: 'spotify',
			timeoutMs: 15_000,
			headers: { Accept: 'application/json' },
		});
		const json = JSON.parse(await res.text()) as Record<string, unknown>;
		return {
			title: typeof json.title === 'string' ? json.title : undefined,
			artist_name: typeof json.artist_name === 'string' ? json.artist_name : undefined,
			thumbnail_url: typeof json.thumbnail_url === 'string' ? json.thumbnail_url : undefined,
		};
	}
}

/** yt-dlp generic fallback provider for URLs no other provider matched. */
export class GenericProvider implements MusicProvider {
	id = 'generic';
	label = 'Other sites (yt-dlp)';

	constructor(private ytdlp: YtDlp) {}

	canHandle(): boolean {
		return true;
	}

	async resolve(url: string): Promise<ResolveResult> {
		return this.ytdlp.resolve(url);
	}

	async search(): Promise<SearchResult[]> {
		return [];
	}
}

const log = logger.component('providers');

/** Registry + circuit breaker for providers. */
export class ProviderManager {
	private providers = new Map<string, MusicProvider>();
	private failures = new Map<string, { count: number; openUntil: number }>();

	constructor(
		private enabled: () => { youtube: boolean; soundcloud: boolean; direct: boolean; radio: boolean; spotifyMetadata: boolean },
		private breakerConfig: () => { failures: number; cooldownSec: number },
	) {}

	register(provider: MusicProvider): void {
		this.providers.set(provider.id, provider);
	}

	get(id: string): MusicProvider | undefined {
		return this.providers.get(id);
	}

	all(): MusicProvider[] {
		return [...this.providers.values()];
	}

	isAvailable(id: string): boolean {
		const state = this.failures.get(id);
		if (!state) return true;
		if (state.openUntil <= Date.now()) return true; // half-open: allow a probe
		return false;
	}

	private recordSuccess(id: string): void {
		this.failures.delete(id);
	}

	private recordFailure(id: string): void {
		const cfg = this.breakerConfig();
		const state = this.failures.get(id) ?? { count: 0, openUntil: 0 };
		state.count += 1;
		if (state.count >= cfg.failures) {
			state.openUntil = Date.now() + cfg.cooldownSec * 1000;
			log.warn(`Provider ${id} circuit breaker OPEN for ${cfg.cooldownSec}s after ${state.count} failures`);
		}
		this.failures.set(id, state);
	}

	/** Find the provider for a URL among enabled + healthy providers. */
	detect(url: string): MusicProvider | undefined {
		for (const p of this.providers.values()) {
			if (!this.enabledFor(p.id)) continue;
			if (!this.isAvailable(p.id)) continue;
			if (p.canHandle(url)) return p;
		}
		return undefined;
	}

	enabledFor(id: string): boolean {
		const e = this.enabled();
		switch (id) {
			case 'youtube':
			case 'soundcloud':
			case 'direct':
			case 'radio':
			case 'spotify':
				return e[id as keyof typeof e];
			default:
				return true;
		}
	}

	async resolve(provider: MusicProvider, url: string): Promise<ResolveResult> {
		try {
			const result = await provider.resolve(url);
			this.recordSuccess(provider.id);
			return result;
		} catch (err) {
			if (!(err instanceof MediaError) || err.code !== 'NOT_FOUND') this.recordFailure(provider.id);
			throw err;
		}
	}

	/** Search across enabled providers in priority order. */
	async search(query: string, limit: number, priority: string[]): Promise<{ provider: string; results: SearchResult[] }[]> {
		const out: { provider: string; results: SearchResult[] }[] = [];
		for (const id of priority) {
			const provider = this.providers.get(id);
			if (!provider || !this.enabledFor(id) || !this.isAvailable(id)) continue;
			if (typeof provider.search !== 'function') continue;
			try {
				const results = await provider.search(query, limit);
				if (results.length > 0) out.push({ provider: id, results });
			} catch (err) {
				this.recordFailure(id);
				log.debug(`Search on ${id} failed: ${err instanceof Error ? err.message : String(err)}`);
			}
		}
		return out;
	}
}
