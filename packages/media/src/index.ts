export { MediaError, toMediaError } from './errors.js';
export type { MediaErrorCode } from './errors.js';
export { ProxyManager, buildProxyUrl } from './proxy.js';
export type { ProxyEndpoint, MediaFetchRequest } from './proxy.js';
export { assertSafeMediaUrl, isPrivateAddress, redactUrl } from './ssrf.js';
export { YtDlp } from './ytdlp.js';
export {
	ProviderManager,
	YtDlpProvider,
	DirectProvider,
	RadioProvider,
	SpotifyMetadataProvider,
	GenericProvider,
} from './providers.js';
export type { MusicProvider, ResolveResult } from './providers.js';
export { Resolver } from './resolver.js';
export type { Resolution } from './resolver.js';
export { detectSource, isUrl } from './detect.js';
export { scoreMatch, titleSimilarity, isPlausibleSameTrack, jaroWinkler } from './match.js';
export { AudioPipeline, applyGain } from './ffmpeg.js';
export type { AudioInput, AudioPipelineOptions } from './ffmpeg.js';
export { IcyDemuxer, parseIcyTitle, readIcyHeaders } from './icy.js';

import type { ConfigManager } from '@cadence/core';
import { ProviderManager } from './providers.js';
import { YtDlpProvider, DirectProvider, RadioProvider, SpotifyMetadataProvider, GenericProvider } from './providers.js';
import { YtDlp } from './ytdlp.js';
import { Resolver } from './resolver.js';
import type { ProxyManager } from './proxy.js';

export interface MediaDeps {
	config: ConfigManager;
	proxy: ProxyManager;
	ytdlpPath: string;
	ytdlpCacheDir?: string;
}

/** Wire the whole media engine together (composition root helper). */
export function createMediaEngine(deps: MediaDeps): { providers: ProviderManager; resolver: Resolver; ytdlp: YtDlp } {
	const ytdlp = new YtDlp({
		binary: deps.ytdlpPath,
		proxyManager: deps.proxy,
		resolveTimeoutMs: deps.config.get().providers.resolveTimeoutSec * 1000,
		retries: deps.config.get().providers.retries,
		cacheDir: deps.ytdlpCacheDir,
	});
	const providers = new ProviderManager(
		() => deps.config.get().providers,
		() => ({
			failures: deps.config.get().providers.circuitBreakerFailures,
			cooldownSec: deps.config.get().providers.circuitBreakerCooldownSec,
		}),
	);
	providers.register(new YtDlpProvider('youtube', 'YouTube', ['youtube.com', 'youtu.be'], ytdlp, 'ytsearch'));
	providers.register(new YtDlpProvider('soundcloud', 'SoundCloud', ['soundcloud.com'], ytdlp, 'scsearch'));
	const direct = new DirectProvider(deps.proxy, ytdlp);
	providers.register(direct);
	providers.register(new RadioProvider(deps.proxy, direct));
	providers.register(new SpotifyMetadataProvider(deps.proxy));
	providers.register(new GenericProvider(ytdlp));
	const resolver = new Resolver(providers, ytdlp, deps.proxy, deps.config);
	return { providers, resolver, ytdlp };
}
