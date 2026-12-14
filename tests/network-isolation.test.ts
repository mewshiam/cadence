import http from 'node:http';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { Db, EventBus, ConfigManager, RuntimeStore } from '@cadence/core';
import { Socks5TestServer } from './fixtures/socks5-server.js';
import { HttpProxyTestServer } from './fixtures/http-proxy-server.js';
import { ProxyManager } from '../packages/media/src/proxy.js';
import { MediaError } from '../packages/media/src/errors.js';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { ProxyProtocol } from '@cadence/shared';

let tmpDir: string;
let targetServer: http.Server;
let targetPort = 0;

/** The "media origin" — an HTTP server the proxy must tunnel to. */
const targetHits: string[] = [];

beforeAll(async () => {
	tmpDir = mkdtempSync(join(tmpdir(), 'cadence-net-'));
	targetServer = http.createServer((req, res) => {
		targetHits.push(req.url ?? '/');
		res.writeHead(200, { 'content-type': 'audio/mpeg' });
		res.end('MEDIA-BYTES');
	});
	await new Promise<void>((resolve) => targetServer.listen(0, '127.0.0.1', resolve));
	targetPort = (targetServer.address() as { port: number }).port;
});

afterAll(() => {
	targetServer.close();
	rmSync(tmpDir, { recursive: true, force: true });
});

interface TestCtx {
	db: Db;
	events: EventBus;
	store: RuntimeStore;
	config: ConfigManager;
	proxy: ProxyManager;
}

function makeProxyManager(env: Record<string, string | undefined> = {}): TestCtx {
	const db = new Db(tmpDir, `test-${Date.now()}-${Math.random().toString(36).slice(2)}.db`);
	const events = new EventBus();
	const store = new RuntimeStore(db);
	const config = new ConfigManager(store, events, env);
	const proxy = new ProxyManager(config, events, (p) => store.saveProxyState(p), store.loadProxyState());
	return { db, events, store, config, proxy };
}

function proxiedUrl(path: string): string {
	// The SSRF guard blocks loopback unless allowed — tests opt in, exactly
	// like a self-hosted media server deployment would.
	return `http://127.0.0.1:${targetPort}${path}`;
}

function configureProxy(ctx: TestCtx, protocol: ProxyProtocol, host: string, port: number, auth?: { username: string; password: string }) {
	ctx.config.setValues('advanced', { allowPrivateNetworks: true });
	ctx.config.setValues('proxy', {
		enabled: true,
		protocol,
		host,
		port,
		username: auth?.username ?? '',
		password: auth?.password ?? '',
	});
}

describe('network isolation: media plane', () => {
	it('routes media requests through SOCKS5 (socks5h keeps DNS remote)', async () => {
		const socks = new Socks5TestServer();
		const socksPort = await socks.listen();
		const ctx = makeProxyManager();
		configureProxy(ctx, 'socks5h', '127.0.0.1', socksPort);

		const res = await ctx.proxy.fetch(proxiedUrl('/via-socks5h'), { source: 'test' });
		expect(await res.text()).toBe('MEDIA-BYTES');
		expect(socks.connections.length).toBe(1);
		expect(socks.connections[0]!.host).toBe('127.0.0.1');
		expect(ctx.proxy.getStatus().status).toBe('ok');
		expect(ctx.store.loadProxyState().lastSuccessAt).toBeTypeOf('number');
		socks.close();
		ctx.db.close();
	});

	it('socks5 (local DNS) resolves and connects by IP', async () => {
		const socks = new Socks5TestServer();
		const socksPort = await socks.listen();
		const ctx = makeProxyManager();
		configureProxy(ctx, 'socks5', '127.0.0.1', socksPort);

		const res = await ctx.proxy.fetch(proxiedUrl('/via-socks5'), { source: 'test' });
		expect(await res.text()).toBe('MEDIA-BYTES');
		expect(socks.connections.length).toBe(1);
		// Local DNS: the IP was sent to the proxy, not the hostname.
		expect(socks.connections[0]!.host).toMatch(/^\d+\.\d+\.\d+\.\d+$/);
		socks.close();
		ctx.db.close();
	});

	it('requires valid credentials when the proxy enforces auth', async () => {
		const socks = new Socks5TestServer({ auth: { username: 'u1', password: 'p1' } });
		const socksPort = await socks.listen();
		const ctx = makeProxyManager();
		configureProxy(ctx, 'socks5h', '127.0.0.1', socksPort, { username: 'u1', password: 'wrong' });

		await expect(ctx.proxy.fetch(proxiedUrl('/auth'), { source: 'test' })).rejects.toBeInstanceOf(MediaError);
		expect(ctx.proxy.getStatus().status).toBe('error');
		expect(ctx.store.loadProxyState().lastError).toBeTruthy();
		// Now with correct credentials.
		ctx.config.setValues('proxy', { password: 'p1' });
		const res = await ctx.proxy.fetch(proxiedUrl('/auth-ok'), { source: 'test' });
		expect(await res.text()).toBe('MEDIA-BYTES');
		expect(socks.connections[0]?.user).toBe('u1');
		socks.close();
		ctx.db.close();
	});

	it('fails CLOSED when the proxy is unreachable (never fetches directly)', async () => {
		const ctx = makeProxyManager();
		// Nothing listens on port 9.
		configureProxy(ctx, 'socks5h', '127.0.0.1', 9);
		const before = targetHits.length;
		await expect(ctx.proxy.fetch(proxiedUrl('/must-not-direct'), { source: 'test' })).rejects.toBeInstanceOf(
			MediaError,
		);
		expect(targetHits.length).toBe(before);
		ctx.db.close();
	});

	it('classifies proxy-unreachable as PROXY_UNAVAILABLE', async () => {
		const ctx = makeProxyManager();
		configureProxy(ctx, 'socks5h', '127.0.0.1', 9);
		const err = await ctx.proxy.fetch(proxiedUrl('/x'), { source: 'test' }).catch((e) => e);
		expect(err).toBeInstanceOf(MediaError);
		expect((err as MediaError).code).toBe('PROXY_UNAVAILABLE');
		ctx.db.close();
	});

	it('tunnels plain http through an HTTP proxy and records the request', async () => {
		const httpProxy = new HttpProxyTestServer();
		const proxyPort = await httpProxy.listen();
		const ctx = makeProxyManager();
		configureProxy(ctx, 'http', '127.0.0.1', proxyPort);

		const res = await ctx.proxy.fetch(proxiedUrl('/via-http-proxy'), { source: 'test' });
		expect(await res.text()).toBe('MEDIA-BYTES');
		// The proxy observed the request (either absolute-form HTTP or CONNECT).
		expect(httpProxy.httpRequests.length + httpProxy.connectRequests.length).toBe(1);
		httpProxy.close();
		ctx.db.close();
	});

	it('builds yt-dlp --proxy arguments for every protocol', async () => {
		const ctx = makeProxyManager();
		ctx.config.setValues('proxy', { enabled: true, protocol: 'socks5h', host: 'proxy.example', port: 1080, username: 'user', password: 'secret' });
		expect(ctx.proxy.proxyArgForYtDlp()).toBe('socks5h://user:secret@proxy.example:1080');
		ctx.config.setValues('proxy', { protocol: 'socks5', username: '', password: '' });
		expect(ctx.proxy.proxyArgForYtDlp()).toBe('socks5://proxy.example:1080');
		ctx.config.setValues('proxy', { protocol: 'http' });
		expect(ctx.proxy.proxyArgForYtDlp()).toBe('http://proxy.example:1080');
		// Credentials never appear in the status object.
		expect(JSON.stringify(ctx.proxy.getStatus())).not.toContain('secret');
		ctx.db.close();
	});

	it('per-source overrides take precedence over the default proxy', async () => {
		const socksA = new Socks5TestServer();
		const portA = await socksA.listen();
		const socksB = new Socks5TestServer();
		const portB = await socksB.listen();
		const ctx = makeProxyManager();
		ctx.config.setValues('advanced', { allowPrivateNetworks: true });
		ctx.config.setValues('proxy', {
			enabled: true,
			protocol: 'socks5h',
			host: '127.0.0.1',
			port: portA,
			sourceOverrides: {
				youtube: { enabled: true, protocol: 'socks5h', host: '127.0.0.1', port: portB },
			},
		});
		await ctx.proxy.fetch(proxiedUrl('/default-source'), { source: 'soundcloud' });
		await ctx.proxy.fetch(proxiedUrl('/override-source'), { source: 'youtube' });
		expect(socksA.connections.length).toBe(1);
		expect(socksB.connections.length).toBe(1);
		socksA.close();
		socksB.close();
		ctx.db.close();
	});

	it('environment variables seed proxy configuration (container bootstrap)', async () => {
		const socks = new Socks5TestServer();
		const socksPort = await socks.listen();
		const ctx = makeProxyManager({
			CADENCE_PROXY_ENABLED: 'true',
			CADENCE_PROXY_PROTOCOL: 'socks5h',
			CADENCE_PROXY_HOST: '127.0.0.1',
			CADENCE_PROXY_PORT: String(socksPort),
		});
		ctx.config.setValues('advanced', { allowPrivateNetworks: true });
		const res = await ctx.proxy.fetch(proxiedUrl('/via-env'), { source: 'test' });
		expect(await res.text()).toBe('MEDIA-BYTES');
		expect(socks.connections.length).toBe(1);
		expect(ctx.config.getEnvPinned()).toContain('proxy.host');
		socks.close();
		ctx.db.close();
	});
});
