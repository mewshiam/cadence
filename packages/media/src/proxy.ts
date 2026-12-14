import net from 'node:net';
import tls from 'node:tls';
import { lookup } from 'node:dns/promises';
import { Agent, ProxyAgent, fetch as undiciFetch, type Dispatcher, type RequestInit as UndiciRequestInit } from 'undici';
import { SocksClient } from 'socks';
import type { EventBus } from '@cadence/core';
import { logger } from '@cadence/core';
import type { ProxyStatus, ProxyProtocol } from '@cadence/shared';
import { proxyProtocolToUrlScheme } from '@cadence/shared';
import type { ConfigManager } from '@cadence/core';
import { MediaError, toMediaError } from './errors.js';
import { assertSafeMediaUrl, redactUrl } from './ssrf.js';

export type ProxyEndpoint = {
	enabled: boolean;
	protocol: ProxyProtocol;
	host: string;
	port: number;
	username: string;
	password: string;
};

export interface MediaFetchRequest {
	/** Media source id (provider id or "ytdlp") — used for per-source overrides + counters. */
	source?: string;
	method?: 'GET' | 'HEAD';
	headers?: Record<string, string>;
	timeoutMs?: number;
	/** Internal fetches (SSRF validation bypass is never allowed; only for the test URL probe). */
	allowPrivateNetworksOverride?: boolean;
}

/**
 * The media plane's ONLY HTTP client. Every media request — extraction,
 * metadata, artwork, audio streams, radio — goes through `fetch()` here.
 * When a proxy is configured and it fails, the request fails
 * (PROXY_UNAVAILABLE). There is no direct-connection fallback code path.
 */
export class ProxyManager {
	private dispatchers = new Map<string, Dispatcher>();
	private sourceCounters = new Map<string, { requests: number; failed: number }>();
	private status: ProxyStatus = {
		enabled: false,
		protocol: 'socks5h',
		endpointRedacted: '',
		hasAuth: false,
		status: 'disabled',
		requests: 0,
		requestsFailed: 0,
	};
	private readonly log = logger.component('proxy');

	constructor(
		private config: ConfigManager,
		private events: EventBus,
		private onStatePersist: (patch: { lastSuccessAt?: number; lastError?: string | null; lastErrorAt?: number }) => void,
		private persisted: { lastSuccessAt: number | null; lastError: string | null; lastErrorAt: number | null },
	) {
		this.rebuildStatus();
		events.on('settings:changed', (change) => {
			if (change && (change as { section?: string }).section === 'proxy') {
				this.rebuildDispatchers();
				this.rebuildStatus();
			}
		});
		this.rebuildDispatchers();
	}

	// ---- configuration -----------------------------------------------------

	private endpointFor(source?: string): ProxyEndpoint & { override: boolean } {
		const p = this.config.get().proxy;
		const override = source ? p.sourceOverrides[source] : undefined;
		if (override) {
			return { ...override, username: override.username ?? '', password: override.password ?? '', override: true };
		}
		return { enabled: p.enabled, protocol: p.protocol, host: p.host, port: p.port, username: p.username, password: p.password, override: false };
	}

	/** Effective proxy URL for a source, or null when this source is direct. */
	proxyUrl(source?: string): string | null {
		const ep = this.endpointFor(source);
		if (!ep.enabled) return null;
		return buildProxyUrl(ep.protocol, ep.host, ep.port, ep.username || undefined, ep.password || undefined);
	}

	/** The `--proxy` argument value for yt-dlp (null = no proxying). */
	proxyArgForYtDlp(): string | null {
		return this.proxyUrl('ytdlp');
	}

	// ---- dispatchers ---------------------------------------------------------

	private rebuildDispatchers(): void {
		const old = [...this.dispatchers.values()];
		this.dispatchers.clear();
		for (const d of old) {
			// deno-lint-ignore no-explicit-any
			void (d as any).close?.().catch?.(() => {});
		}
	}

	private dispatcherFor(source?: string): Dispatcher {
		const ep = this.endpointFor(source);
		const key = ep.override ? `src:${source}` : 'default';
		if (!ep.enabled) {
			// Direct connections are only ever built from this explicit
			// branch, which is reached solely when proxying is disabled in
			// configuration — never as a fallback.
			return new Agent();
		}
		const existing = this.dispatchers.get(key);
		if (existing) return existing;
		const dispatcher = buildProxyDispatcher(ep);
		this.dispatchers.set(key, dispatcher);
		return dispatcher;
	}

	private rebuildStatus(): void {
		const p = this.config.get().proxy;
		if (!p.enabled) {
			this.status.enabled = false;
			this.status.protocol = p.protocol;
			this.status.endpointRedacted = '';
			this.status.hasAuth = Boolean(p.username || p.password);
			this.status.status = 'disabled';
		} else {
			this.status.enabled = true;
			this.status.protocol = p.protocol;
			this.status.endpointRedacted = `${p.host}:${p.port}`;
			this.status.hasAuth = Boolean(p.username || p.password);
			// Keep the last observed outcome ('unknown' until first request).
			if (this.status.status === 'disabled') this.status.status = 'unknown';
		}
		this.events.emit('proxy:status', this.getStatus());
	}

	getStatus(): ProxyStatus {
		return {
			...this.status,
			lastSuccessAt: this.persisted.lastSuccessAt ?? undefined,
			lastError: this.persisted.lastError ?? undefined,
			lastErrorAt: this.persisted.lastErrorAt ?? undefined,
		};
	}

	getSourceCounters(): Record<string, { requests: number; failed: number }> {
		return Object.fromEntries(this.sourceCounters.entries());
	}

	// ---- the media fetch ------------------------------------------------------

	/**
	 * Fetch a media URL through the configured proxy. Fail-closed: when a
	 * proxy is configured and unreachable, throws PROXY_UNAVAILABLE. Never
	 * retries directly.
	 */
	async fetch(rawUrl: string, req: MediaFetchRequest = {}): Promise<Response> {
		const source = req.source ?? 'unknown';
		const settings = this.config.get();
		const url = await assertSafeMediaUrl(rawUrl, {
			allowPrivateNetworks:
				req.allowPrivateNetworksOverride ?? settings.advanced.allowPrivateNetworks,
			resolveDns: this.resolveDnsLocally(source),
		});
		const counter = this.sourceCounters.get(source) ?? { requests: 0, failed: 0 };
		counter.requests += 1;
		this.sourceCounters.set(source, counter);
		this.status.requests += 1;
		const ep = this.endpointFor(source);
		const init: UndiciRequestInit = {
			method: req.method ?? 'GET',
			headers: req.headers,
			dispatcher: this.dispatcherFor(source),
			signal: AbortSignal.timeout(req.timeoutMs ?? 30_000),
		};
		try {
			const res = await undiciFetch(url, init);
			if (!res.ok) {
				throw new MediaError('HTTP_ERROR', `HTTP ${res.status} for ${redactUrl(rawUrl)}`, res.status);
			}
			if (ep.enabled) {
				this.persisted.lastSuccessAt = Date.now();
				this.onStatePersist({ lastSuccessAt: this.persisted.lastSuccessAt });
				this.status.status = 'ok';
				this.status.lastSuccessAt = this.persisted.lastSuccessAt;
			}
			return res as unknown as Response;
		} catch (err) {
			counter.failed += 1;
			this.status.requestsFailed += 1;
			const mediaErr = err instanceof MediaError ? err : classifyFetchError(err, ep.enabled);
			if (ep.enabled && (mediaErr.code === 'PROXY_UNAVAILABLE' || mediaErr.code === 'PROXY_AUTH_FAILED')) {
				this.persisted.lastError = mediaErr.message;
				this.persisted.lastErrorAt = Date.now();
				this.status.status = 'error';
				this.onStatePersist({ lastError: mediaErr.message, lastErrorAt: this.persisted.lastErrorAt });
				this.events.emit('proxy:status', this.getStatus());
			}
			this.log.warn(`Media fetch failed [${source}] ${mediaErr.code}: ${mediaErr.message}`);
			throw mediaErr;
		}
	}

	/** Whether DNS for this source resolves locally (socks5 without remote DNS, or direct). */
	private resolveDnsLocally(source?: string): boolean {
		const ep = this.endpointFor(source);
		return !ep.enabled || ep.protocol === 'socks5';
	}

	// ---- diagnostics ------------------------------------------------------------

	/** Probe the media plane end-to-end via the configured proxy. */
	async testConnection(url?: string): Promise<{ ok: boolean; latencyMs: number; httpStatus?: number; error?: string }> {
		const testUrl = url ?? this.config.get().proxy.testUrl;
		const started = Date.now();
		try {
			const res = await this.fetch(testUrl, { source: 'proxy-test', method: 'GET', timeoutMs: 15_000 });
			void res.body?.cancel();
			return { ok: true, latencyMs: Date.now() - started, httpStatus: res.status };
		} catch (err) {
			const mediaErr = err instanceof MediaError ? err : toMediaError(err, 'proxy test');
			return { ok: false, latencyMs: Date.now() - started, error: `${mediaErr.code}: ${mediaErr.message}` };
		}
	}
}

/** Build `scheme://[user:pass@]host:port` for yt-dlp's --proxy flag. */
export function buildProxyUrl(
	protocol: ProxyProtocol,
	host: string,
	port: number,
	username?: string,
	password?: string,
): string {
	const scheme = proxyProtocolToUrlScheme(protocol);
	const auth = username ? `${encodeURIComponent(username)}${password ? `:${encodeURIComponent(password)}` : ''}@` : '';
	return `${scheme}://${auth}${host}:${port}`;
}

function classifyFetchError(err: unknown, proxyEnabled: boolean): MediaError {
	// undici wraps failures in TypeError('fetch failed') with the real cause
	// nested in `cause` — gather the whole chain for classification.
	const chain: string[] = [];
	let cursor: unknown = err;
	for (let depth = 0; depth < 5 && cursor; depth += 1) {
		if (cursor instanceof Error) {
			chain.push(cursor.message, String((cursor as Error & { code?: unknown }).code ?? ''));
			cursor = (cursor as Error).cause;
		} else {
			chain.push(String(cursor));
			break;
		}
	}
	const msg = chain.filter(Boolean).join(': ') || 'unknown error';
	const lower = msg.toLowerCase();
	if (proxyEnabled) {
		if (lower.includes('socks') || lower.includes('proxy')) {
			if (lower.includes('authentication')) return new MediaError('PROXY_AUTH_FAILED', `Proxy rejected credentials: ${msg}`, undefined, err);
			return new MediaError('PROXY_UNAVAILABLE', `Proxy connection failed: ${msg}`, undefined, err);
		}
		// When a proxy is configured, connection-level failures most often
		// mean the proxy itself is unreachable or dropped us — classify
		// accordingly (fail closed, never retry direct).
		if (
			lower.includes('econnrefused') ||
			lower.includes('econnreset') ||
			lower.includes('epipe') ||
			lower.includes('other side closed') ||
			lower.includes('socket') ||
			lower.includes('connect')
		) {
			return new MediaError('PROXY_UNAVAILABLE', `Proxy connection failed: ${msg}`, undefined, err);
		}
	}
	return toMediaError(err, 'media fetch');
}

/** Build an undici dispatcher that tunnels through a SOCKS5 proxy. */
function buildProxyDispatcher(ep: ProxyEndpoint): Dispatcher {
	if (ep.protocol === 'http' || ep.protocol === 'https') {
		const uri = buildProxyUrl(ep.protocol, ep.host, ep.port);
		return new ProxyAgent({
			uri,
			token: ep.username ? `Basic ${Buffer.from(`${ep.username}:${ep.password}`).toString('base64')}` : undefined,
		});
	}
	// SOCKS5 / SOCKS5h: custom undici Agent whose connector tunnels the TCP
	// connection through the proxy. socks5h (default) keeps DNS remote —
	// the hostname is sent to the proxy; socks5 resolves locally first
	// (which also enables the local SSRF address check).
	const remoteDns = ep.protocol === 'socks5h';
	const connector = (options: unknown, callback: unknown) => {
		void connectThroughSocks(options as ConnectOptions, ep, remoteDns, callback as ConnectCallback);
	};
	const agent = new Agent({ connect: connector as never });
	return agent;
}

type ConnectCallback = (err: Error | null, socket?: net.Socket) => void;

interface ConnectOptions {
	hostname: string;
	port: number | string;
	protocol: string;
}

async function connectThroughSocks(
	options: ConnectOptions,
	ep: ProxyEndpoint,
	remoteDns: boolean,
	callback: (err: Error | null, socket?: net.Socket) => void,
): Promise<void> {
	try {
		const port = Number(options.port) || (options.protocol === 'https:' ? 443 : 80);
		let destinationHost = options.hostname;
		if (!remoteDns) {
			// Local DNS: resolve here, pass the IP to the proxy.
			const records = await lookup(options.hostname, { all: true });
			destinationHost = records[0]?.address ?? options.hostname;
		}
		const { socket } = await SocksClient.createConnection({
			proxy: {
				host: ep.host,
				port: ep.port,
				type: 5,
				userId: ep.username || undefined,
				password: ep.password || undefined,
			},
			command: 'connect',
			destination: { host: destinationHost, port },
		});
		if (options.protocol === 'https:') {
			const tlsSocket = tls.connect({
				socket,
				servername: options.hostname,
				rejectUnauthorized: true,
			});
			tlsSocket.once('secureConnect', () => callback(null, tlsSocket as unknown as net.Socket));
			tlsSocket.once('error', (err) => callback(err));
		} else {
			callback(null, socket);
		}
	} catch (err) {
		const msg = err instanceof Error ? err.message : String(err);
		const code = msg.toLowerCase().includes('authentication')
			? new MediaError('PROXY_AUTH_FAILED', `Proxy rejected credentials: ${msg}`, undefined, err)
			: new MediaError('PROXY_UNAVAILABLE', `Proxy connection failed: ${msg}`, undefined, err);
		callback(code);
	}
}
