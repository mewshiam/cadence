import type { ResolvedTrack, SearchResult, TrackMeta } from '@cadence/shared';
import type { ProviderManager, ResolveResult } from './providers.js';
import type { YtDlp } from './ytdlp.js';
import type { ProxyManager } from './proxy.js';
import type { ConfigManager } from '@cadence/core';
import { logger } from '@cadence/core';
import { MediaError } from './errors.js';
import { isPlausibleSameTrack, scoreMatch, type MatchScore } from './match.js';
import { detectSource, isUrl } from './detect.js';

export type Resolution =
	| { kind: 'track'; track: ResolvedTrack; fallback?: { reason: string; confidence: number; fromProvider: string } }
	| { kind: 'playlist'; tracks: ResolvedTrack[]; title?: string }
	| { kind: 'search'; results: { provider: string; results: SearchResult[] }[] }
	| {
			kind: 'offer';
			reason: string;
			target: { title: string; artist?: string; durationSec?: number };
			candidates: { result: SearchResult; score: MatchScore }[];
	  }
	| { kind: 'error'; code: string; message: string };

/**
 * The music resolution engine: URL auto-detection, provider selection and
 * the intelligent alternative-source fallback
 * (docs/ARCHITECTURE.md §7.1–7.2).
 */
export class Resolver {
	private readonly log = logger.component('resolver');

	constructor(
		private providers: ProviderManager,
		private ytdlp: YtDlp,
		private proxy: ProxyManager,
		private config: ConfigManager,
	) {}

	/**
	 * Resolve a user request (URL or search text) into playable track(s),
	 * search results, an offer of alternatives, or a classified error.
	 */
	async resolveRequest(input: string, opts: { limit?: number } = {}): Promise<Resolution> {
		const settings = this.config.get();
		const enabled = {
			youtube: settings.providers.youtube,
			soundcloud: settings.providers.soundcloud,
			direct: settings.providers.direct,
			radio: settings.providers.radio,
			spotifyMetadata: settings.providers.spotifyMetadata,
		};

		// Search text → search across enabled providers in priority order.
		if (!isUrl(input)) {
			const grouped = await this.providers.search(input, opts.limit ?? 5, settings.providers.priority);
			if (grouped.length === 0) {
				return { kind: 'error', code: 'NO_RESULTS', message: `No results for "${input.slice(0, 100)}"` };
			}
			return { kind: 'search', results: grouped };
		}

		// URL → auto-detect the provider and resolve.
		const detected = detectSource(input, enabled);
		if (detected.kind === 'provider' && detected.provider !== 'generic') {
			const provider = this.providers.get(detected.provider);
			if (!provider || !this.providers.enabledFor(detected.provider)) {
				return { kind: 'error', code: 'PROVIDER_DISABLED', message: `Provider ${detected.provider} is disabled` };
			}
			if (!this.providers.isAvailable(detected.provider)) {
				return {
					kind: 'error',
					code: 'PROVIDER_UNAVAILABLE',
					message: `${provider.label} is temporarily unavailable (circuit breaker open)`,
				};
			}
			return this.resolveWithProviderObj(provider, input);
		}
		// Unknown http(s) URL → yt-dlp generic extractor.
		const generic = this.providers.get('generic');
		if (!generic) return { kind: 'error', code: 'NO_PROVIDER', message: 'No provider for this URL' };
		return this.resolveWithProviderObj(generic, input);
	}

	private async resolveWithProviderObj(
		provider: { id: string; label: string; resolve(url: string): Promise<ResolveResult> },
		url: string,
	): Promise<Resolution> {
		let result: ResolveResult;
		try {
			result = await this.providers.resolve(provider as never, url);
		} catch (err) {
			const mediaErr = err instanceof MediaError ? err : null;
			const code = mediaErr?.code ?? 'UNEXPECTED';
			const message = err instanceof Error ? err.message : String(err);
			this.log.warn(`Resolve failed via ${provider.id}: ${code}: ${message}`);
			// Provider failures fall through to the fallback engine.
			return this.tryFallback(url, provider.id, mediaErr);
		}
		return this.interpretResult(result, provider.id);
	}

	private async interpretResult(result: ResolveResult, providerId: string): Promise<Resolution> {
		if (Array.isArray(result)) {
			return { kind: 'playlist', tracks: result };
		}
		// Spotify/oEmbed metadata result → find a playable track.
		if (result.streamFormat === 'search') {
			return this.findPlayableForMetadata(result, providerId);
		}
		return { kind: 'track', track: result };
	}

	/** Metadata-only track (e.g. Spotify link) → best playable alternative. */
	private async findPlayableForMetadata(meta: TrackMeta, fromProvider: string): Promise<Resolution> {
		const resolution = await this.searchAndScore(meta, fromProvider, `Metadata source ${fromProvider} is not directly playable`);
		return resolution;
	}

	/**
	 * The intelligent fallback engine. Called when a provider failed to
	 * deliver a playable track. Finds the same track on other providers
	 * using its title/artist/duration, scores every candidate and either
	 * plays a reliable substitute or offers alternatives.
	 */
	private async tryFallback(url: string, failedProvider: string, err: MediaError | null): Promise<Resolution> {
		const settings = this.config.get().providers;
		if (!settings.fallbackEnabled) {
			return {
				kind: 'error',
				code: err?.code ?? 'EXTRACTION_FAILED',
				message: err?.message ?? 'Resolution failed',
			};
		}
		// Try to recover track metadata for the failing URL.
		const meta = await this.recoverMetadata(url, failedProvider);
		if (!meta) {
			// Without metadata we cannot safely substitute anything.
			return {
				kind: 'error',
				code: err?.code ?? 'EXTRACTION_FAILED',
				message: `${err?.message ?? 'Resolution failed'} — no alternative could be identified`,
			};
		}
		return this.searchAndScore(meta, failedProvider, `${failedProvider} could not play this track (${err?.code ?? 'error'})`);
	}

	/** Search alternative providers for the same track and score candidates. */
	private async searchAndScore(meta: TrackMeta, failedProvider: string, reason: string): Promise<Resolution> {
		const settings = this.config.get().providers;
		const query = [meta.title, meta.artist].filter(Boolean).join(' ');
		const priority = settings.priority.filter((p) => p !== failedProvider && p !== 'spotify' && p !== 'generic');
		const grouped = await this.providers.search(query, 5, priority.length > 0 ? priority : ['youtube', 'soundcloud']);
		const candidates: { result: SearchResult; score: MatchScore }[] = [];
		for (const group of grouped) {
			for (const result of group.results) {
				const score = scoreMatch(meta, result);
				if (isPlausibleSameTrack(score)) {
					candidates.push({ result, score });
				}
			}
		}
		candidates.sort((a, b) => b.score.confidence - a.score.confidence);

		const best = candidates[0];
		if (best && best.score.confidence >= settings.fallbackThreshold) {
			// Auto-play a reliable match.
			const track = await this.resolveSearchResultToTrack(best.result);
			if (track) {
				this.log.info(
					`Fallback: "${meta.title}" → "${track.title}" via ${track.provider} (confidence ${best.score.confidence.toFixed(2)})`,
				);
				return {
					kind: 'track',
					track: { ...track, substitutedFrom: failedProvider, matchConfidence: best.score.confidence },
					fallback: {
						reason,
						confidence: best.score.confidence,
						fromProvider: failedProvider,
					},
				};
			}
		}
		if (best && best.score.confidence >= settings.fallbackOfferThreshold) {
			// Not confident enough to decide alone — offer alternatives.
			return {
				kind: 'offer',
				reason,
				target: { title: meta.title, artist: meta.artist, durationSec: meta.durationSec },
				candidates: candidates.slice(0, 5),
			};
		}
		return {
			kind: 'error',
			code: 'NO_RELIABLE_ALTERNATIVE',
			message: `${reason} and no reliable alternative was found`,
		};
	}

	/**
	 * Recover track metadata from a failing URL. YouTube links expose
	 * oEmbed metadata even when extraction fails; other providers are
	 * best-effort (currently none).
	 */
	private async recoverMetadata(url: string, failedProvider: string): Promise<TrackMeta | null> {
		if (failedProvider === 'youtube' || /youtube\.com|youtu\.be/i.test(url)) {
			try {
				const res = await this.proxy.fetch(
					`https://www.youtube.com/oembed?format=json&url=${encodeURIComponent(url)}`,
					{ source: 'youtube', timeoutMs: 10_000 },
				);
				const json = JSON.parse(await res.text()) as { title?: string; author_name?: string; thumbnail_url?: string };
				if (!json.title) return null;
				return {
					title: json.title,
					artist: json.author_name,
					thumbnailUrl: json.thumbnail_url,
					provider: 'youtube',
					originalUrl: url,
				};
			} catch {
				return null;
			}
		}
		return null;
	}

	/** Turn a search result handle into a fully resolved track. */
	async resolveSearchResultToTrack(result: SearchResult): Promise<ResolvedTrack | null> {
		try {
			// yt-dlp handles both youtube:... and soundcloud:... URLs and
			// plain video/channel URLs.
			const resolved = await this.ytdlp.resolve(result.handle);
			return resolved;
		} catch (err) {
			this.log.warn(`Failed to resolve search result: ${err instanceof Error ? err.message : String(err)}`);
			return null;
		}
	}

	/**
	 * Pick the first playable result of a search (for `!play <query>`,
	 * which plays rather than lists).
	 */
	async playFromSearch(query: string): Promise<Resolution> {
		const grouped = await this.providers.search(query, 3, this.config.get().providers.priority);
		for (const group of grouped) {
			for (const result of group.results) {
				const track = await this.resolveSearchResultToTrack(result);
				if (track) return { kind: 'track', track };
			}
		}
		return { kind: 'error', code: 'NO_RESULTS', message: `Nothing playable was found for "${query.slice(0, 100)}"` };
	}
}
