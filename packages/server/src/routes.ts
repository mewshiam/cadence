import type { FastifyInstance } from 'fastify';
import type { ConfigManager, Db, LibraryStore, PermissionManager, UserStore, RuntimeStore, logger as loggerType } from '@cadence/core';
import type { Ts3Connection } from '@cadence/ts3';
import type { PlaybackController, QueueManager } from '@cadence/playback';
import type { Resolver } from '@cadence/media';
import { MediaError } from '@cadence/media';
import type { ProxyManager } from '@cadence/media';
import type { RealtimeHub } from './state.js';
import { LoginRateLimiter, newSessionToken, requirePermission, SESSION_TTL_MS, setSessionCookie, clearSessionCookie } from './auth.js';
import type { StateDeps } from './state.js';
import { hashPassword, verifyPassword } from '@cadence/core';
import {
	ALL_PERMISSIONS,
	PERMISSION_LABELS,
	ROLE_PRESETS,
	ROLE_ORDER,
	SETTINGS_SCHEMA,
	validateSettingValue,
} from '@cadence/shared';
import type { Permission, ProxyOverride, RoleId } from '@cadence/shared';
import { buildBackupBundle, restoreBackupBundle, type BackupBundle } from './backup.js';
import { COMMAND_NAMES } from '@cadence/ts3';

export interface ApiDeps extends StateDeps {
	db: Db;
	users: UserStore;
	library: LibraryStore;
	runtime: RuntimeStore;
	permissions: PermissionManager;
	config: ConfigManager;
	resolver: Resolver;
	proxy: ProxyManager;
	queue: QueueManager;
	connection: Ts3Connection;
	playback: PlaybackController;
	hub: RealtimeHub;
	logger: typeof loggerType;
	/** Directory with the SQLite db + identity (for backup notes). */
	dataDir: string;
}

/** Throw an HTTP error Fastify understands. */
function httpError(code: number, message: string): Error {
	const err = new Error(message) as Error & { statusCode: number };
	err.statusCode = code;
	return err;
}

export function registerRoutes(app: FastifyInstance, deps: ApiDeps): void {
	const { users, library, runtime, permissions, config, resolver, proxy, queue, connection, playback, hub } = deps;

	// ---- authentication --------------------------------------------------

	const rateLimiter = new LoginRateLimiter();

	app.post('/api/auth/login', async (req, reply) => {
		const ip = req.ip;
		const limit = rateLimiter.check(ip);
		if (!limit.allowed) {
			return reply.code(429).send({ error: `Too many attempts — retry in ${limit.retryAfterSec}s` });
		}
		const body = (req.body ?? {}) as { username?: string; password?: string };
		if (!body.username || !body.password) {
			return reply.code(400).send({ error: 'Username and password required' });
		}
		const user = users.find(body.username);
		if (!user || !user.enabled || !verifyPassword(body.password, user.passwordHash)) {
			rateLimiter.recordFailure(ip);
			return reply.code(401).send({ error: 'Invalid credentials' });
		}
		rateLimiter.recordSuccess(ip);
		const token = newSessionToken();
		users.createSession(token, user.id, SESSION_TTL_MS, ip);
		users.touchLogin(user.id);
		setSessionCookie(reply, token);
		hub.broadcastActivity('auth', `Dashboard login: ${user.username}`);
		return { user: { id: user.id, username: user.username, role: user.role } };
	});

	app.post('/api/auth/logout', async (req, reply) => {
		const token = readCookie(req);
		if (token) users.deleteSession(token);
		clearSessionCookie(reply);
		return { ok: true };
	});

	app.get('/api/auth/me', async (req) => {
		if (!req.auth.actor) return { user: null, permissions: [] as string[] };
		return {
			user: { id: req.auth.actor.userId, username: req.auth.actor.username, role: req.auth.actor.role },
			permissions: [...req.auth.permissions],
		};
	});

	// ---- health (unauthenticated, for Docker + monitoring) -----------------

	app.get('/api/health', async () => {
		const ts3 = connection.state;
		return {
			status: 'ok',
			uptimeSec: Math.round(process.uptime()),
			subsystems: {
				process: 'ok',
				database: 'ok',
				sidecar: connection.client?.ready ? 'ok' : connection.client ? 'degraded' : 'disabled',
				teamspeak: ts3.connected ? 'ok' : ts3.connecting ? 'connecting' : 'down',
				proxy: !proxy.getStatus().enabled ? 'disabled' : proxy.getStatus().status === 'error' ? 'error' : 'ok',
			},
			version: '0.1.0',
		};
	});

	// ---- state + realtime ------------------------------------------------

	app.get('/api/state', { preHandler: [requirePermission('stats.view')] }, async () => hub.snapshot());

	// ---- playback ----------------------------------------------------------

	const playbackPerm = requirePermission('playback.control');
	app.post('/api/playback/pause', { preHandler: [playbackPerm] }, async () => {
		playback.pause();
		return hub.snapshot().playback;
	});
	app.post('/api/playback/resume', { preHandler: [playbackPerm] }, async () => {
		playback.resume();
		return hub.snapshot().playback;
	});
	app.post('/api/playback/stop', { preHandler: [playbackPerm] }, async () => {
		playback.stop();
		return hub.snapshot().playback;
	});
	app.post('/api/playback/skip', { preHandler: [playbackPerm] }, async (req) => {
		playback.skip(req.auth.actor?.name);
		return hub.snapshot().playback;
	});
	app.post('/api/playback/previous', { preHandler: [playbackPerm] }, async () => {
		playback.previous();
		return hub.snapshot().playback;
	});
	app.post('/api/playback/seek', { preHandler: [playbackPerm] }, async (req) => {
		const body = (req.body ?? {}) as { sec?: number };
		if (typeof body.sec !== 'number' || body.sec < 0) {
			throw httpError(400, 'sec must be a non-negative number');
		}
		playback.seek(body.sec);
		return hub.snapshot().playback;
	});
	app.post('/api/playback/volume', { preHandler: [requirePermission('playback.volume')] }, async (req) => {
		const body = (req.body ?? {}) as { volume?: number };
		if (typeof body.volume !== 'number' || body.volume < 0 || body.volume > 150) {
			throw httpError(400, 'volume must be 0-150');
		}
		playback.setVolume(body.volume, req.auth.actor?.name);
		return hub.snapshot().playback;
	});
	app.post('/api/playback/repeat', { preHandler: [playbackPerm] }, async (req) => {
		const body = (req.body ?? {}) as { mode?: string };
		if (body.mode !== 'off' && body.mode !== 'track' && body.mode !== 'queue') {
			throw httpError(400, 'mode must be off|track|queue');
		}
		playback.setRepeat(body.mode);
		return hub.snapshot().playback;
	});
	app.post('/api/playback/shuffle', { preHandler: [playbackPerm] }, async (req) => {
		const body = (req.body ?? {}) as { on?: boolean };
		playback.setShuffle(Boolean(body.on));
		return hub.snapshot().playback;
	});

	// ---- music: play/search/resolve ----------------------------------------

	app.post('/api/play', { preHandler: [requirePermission('queue.add')] }, async (req) => {
		const body = (req.body ?? {}) as { input?: string; position?: number };
		if (!body.input || typeof body.input !== 'string') {
			throw httpError(400, 'input required (URL or search text)');
		}
		const actor = req.auth.actor!;
		const resolution = await resolver.resolveRequest(body.input);
		switch (resolution.kind) {
			case 'track': {
				queue.add(
					{
						title: resolution.track.title,
						artist: resolution.track.artist,
						durationSec: resolution.track.durationSec,
						thumbnailUrl: resolution.track.thumbnailUrl,
						provider: resolution.track.provider,
						providerTrackId: resolution.track.providerTrackId,
						originalUrl: resolution.track.originalUrl,
						isLive: resolution.track.isLive,
						substitutedFrom: resolution.track.substitutedFrom,
					},
					{ name: actor.name, username: actor.username, origin: 'web' },
					body.position,
				);
				return { added: resolution.track, fallback: resolution.fallback ?? null };
			}
			case 'playlist': {
				let added = 0;
				for (const track of resolution.tracks.slice(0, config.get().queue.maxSize)) {
					try {
						queue.add(
							{
								title: track.title,
								artist: track.artist,
								durationSec: track.durationSec,
								thumbnailUrl: track.thumbnailUrl,
								provider: track.provider,
								providerTrackId: track.providerTrackId,
								originalUrl: track.originalUrl,
								isLive: track.isLive,
							},
							{ name: actor.name, username: actor.username, origin: 'web' },
						);
						added += 1;
					} catch {
						break;
					}
				}
				return { addedCount: added, total: resolution.tracks.length };
			}
			case 'search':
				return { search: resolution.results };
			case 'offer':
				return { offer: { reason: resolution.reason, candidates: resolution.candidates } };
			case 'error':
				throw httpError(400, resolution.message);
		}
	});

	app.post('/api/play-handle', { preHandler: [requirePermission('queue.add')] }, async (req) => {
		const body = (req.body ?? {}) as { handle?: string; title?: string; artist?: string };
		if (!body.handle) throw httpError(400, 'handle required');
		const track = await resolver.resolveSearchResultToTrack({
			title: body.title ?? '',
			artist: body.artist,
			provider: '',
			originalUrl: body.handle,
			handle: body.handle,
		});
		if (!track) throw httpError(400, 'Could not resolve that result');
		queue.add(
			{
				title: track.title,
				artist: track.artist,
				durationSec: track.durationSec,
				thumbnailUrl: track.thumbnailUrl,
				provider: track.provider,
				providerTrackId: track.providerTrackId,
				originalUrl: track.originalUrl,
				isLive: track.isLive,
			},
			{ name: req.auth.actor!.name, username: req.auth.actor!.username, origin: 'web' },
		);
		return { added: track };
	});

	app.get('/api/search', { preHandler: [requirePermission('queue.add')] }, async (req) => {
		const q = (req.query as { q?: string }).q;
		if (!q) throw httpError(400, 'q required');
		hub.addProviderCall();
		const resolution = await resolver.resolveRequest(q);
		if (resolution.kind === 'search') return { results: resolution.results };
		return { results: [] };
	});

	// ---- queue --------------------------------------------------------------

	app.get('/api/queue', { preHandler: [requirePermission('queue.add')] }, async () => ({
		items: [...queue.list],
		totalSec: queue.totalSec(),
	}));
	app.delete('/api/queue', { preHandler: [requirePermission('queue.manage')] }, async (req) => {
		queue.clear(req.auth.actor?.name ?? 'dashboard');
		return { ok: true };
	});
	app.delete('/api/queue/:id', { preHandler: [requirePermission('queue.manageOwn')] }, async (req, reply) => {
		const { id } = req.params as { id: string };
		const item = queue.list.find((i) => i.id === id);
		if (!item) return reply.code(404).send({ error: 'Not in queue' });
		const isOwn = item.addedBy.username === req.auth.actor?.username;
		if (!isOwn && !req.auth.permissions.has('queue.manage')) {
			return reply.code(403).send({ error: 'Not your track' });
		}
		queue.removeById(id);
		return { ok: true };
	});
	app.patch('/api/queue/:id/move', { preHandler: [requirePermission('queue.manage')] }, async (req, reply) => {
		const { id } = req.params as { id: string };
		const body = (req.body ?? {}) as { to?: number };
		const from = queue.list.findIndex((i) => i.id === id) + 1;
		if (from === 0) return reply.code(404).send({ error: 'Not in queue' });
		if (typeof body.to !== 'number' || body.to < 1) {
			throw httpError(400, 'to required');
		}
		queue.move(from, body.to);
		return { ok: true };
	});

	// ---- playlists -------------------------------------------------------------

	app.get('/api/playlists', { preHandler: [requirePermission('playlist.view')] }, async () => {
		return library.listPlaylists().map((p) => ({
			...p,
			items: library.playlistItems(p.id).length,
		}));
	});

	app.post('/api/playlists', { preHandler: [requirePermission('playlist.create')] }, async (req) => {
		const body = (req.body ?? {}) as { name?: string; trackUrls?: string[]; shuffle?: boolean };
		if (!body.name) throw httpError(400, 'name required');
		const playlist = library.createPlaylist(body.name, req.auth.actor!.uid ?? null, req.auth.actor!.userId ?? null);
		if (body.trackUrls?.length) {
			const tracks = await resolveMany(body.trackUrls);
			library.addPlaylistItems(playlist.id, shuffleIf(tracks, body.shuffle), req.auth.actor!.name);
		}
		return { playlist, itemCount: library.playlistItems(playlist.id).length };
	});

	app.get('/api/playlists/:id', { preHandler: [requirePermission('playlist.view')] }, async (req, reply) => {
		const id = Number((req.params as { id: string }).id);
		const playlist = library.getPlaylist(id);
		if (!playlist) return reply.code(404).send({ error: 'Playlist not found' });
		return { playlist, items: library.playlistItems(id) };
	});

	app.patch('/api/playlists/:id', { preHandler: [requirePermission('playlist.manageOwn')] }, async (req, reply) => {
		const id = Number((req.params as { id: string }).id);
		const playlist = library.getPlaylist(id);
		if (!playlist) return reply.code(404).send({ error: 'Playlist not found' });
		if (!canManagePlaylist(req, playlist.ownerUserId)) return reply.code(403).send({ error: 'Not your playlist' });
		const body = (req.body ?? {}) as { name?: string };
		if (body.name) library.renamePlaylist(id, body.name);
		return { ok: true };
	});

	app.delete('/api/playlists/:id', { preHandler: [requirePermission('playlist.manageOwn')] }, async (req, reply) => {
		const id = Number((req.params as { id: string }).id);
		const playlist = library.getPlaylist(id);
		if (!playlist) return reply.code(404).send({ error: 'Playlist not found' });
		if (!canManagePlaylist(req, playlist.ownerUserId)) return reply.code(403).send({ error: 'Not your playlist' });
		library.deletePlaylist(id);
		return { ok: true };
	});

	app.post('/api/playlists/:id/items', { preHandler: [requirePermission('playlist.manageOwn')] }, async (req, reply) => {
		const id = Number((req.params as { id: string }).id);
		const playlist = library.getPlaylist(id);
		if (!playlist) return reply.code(404).send({ error: 'Playlist not found' });
		if (!canManagePlaylist(req, playlist.ownerUserId)) return reply.code(403).send({ error: 'Not your playlist' });
		const body = (req.body ?? {}) as { urls?: string[] };
		if (!body.urls?.length) throw httpError(400, 'urls required');
		const tracks = await resolveMany(body.urls.slice(0, 200));
		library.addPlaylistItems(id, tracks, req.auth.actor?.name ?? null);
		return { added: tracks.length };
	});

	app.delete('/api/playlists/:id/items/:itemId', { preHandler: [requirePermission('playlist.manageOwn')] }, async (req, reply) => {
		const id = Number((req.params as { id: string }).id);
		const playlist = library.getPlaylist(id);
		if (!playlist) return reply.code(404).send({ error: 'Playlist not found' });
		if (!canManagePlaylist(req, playlist.ownerUserId)) return reply.code(403).send({ error: 'Not your playlist' });
		const { itemId } = req.params as { itemId: string };
		library.removePlaylistItem(id, Number(itemId));
		return { ok: true };
	});

	app.post('/api/playlists/:id/items/:itemId/move', { preHandler: [requirePermission('playlist.manageOwn')] }, async (req, reply) => {
		const id = Number((req.params as { id: string }).id);
		const playlist = library.getPlaylist(id);
		if (!playlist) return reply.code(404).send({ error: 'Playlist not found' });
		if (!canManagePlaylist(req, playlist.ownerUserId)) return reply.code(403).send({ error: 'Not your playlist' });
		const { itemId } = req.params as { itemId: string };
		const body = (req.body ?? {}) as { to?: number };
		if (typeof body.to !== 'number') throw httpError(400, 'to required');
		library.movePlaylistItem(id, Number(itemId), body.to);
		return { ok: true };
	});

	app.post('/api/playlists/:id/play', { preHandler: [requirePermission('queue.add')] }, async (req) => {
		const id = Number((req.params as { id: string }).id);
		const playlist = library.getPlaylist(id);
		if (!playlist) throw httpError(404, 'Playlist not found');
		const body = (req.body ?? {}) as { shuffle?: boolean; only?: boolean };
		const items = library.playlistItems(id);
		if (items.length === 0) throw httpError(400, 'Playlist is empty');
		if (body.only) queue.clear('playlist load');
		let added = 0;
		const list = body.shuffle ? shuffleIf(items.map((i) => i.track), true) : items.map((i) => i.track);
		for (const track of list) {
			try {
				queue.add(track, { name: req.auth.actor!.name, username: req.auth.actor!.username, origin: 'web' });
				added += 1;
			} catch {
				break;
			}
		}
		return { added };
	});

	app.get('/api/playlists/:id/export', { preHandler: [requirePermission('playlist.view')] }, async (req, reply) => {
		const id = Number((req.params as { id: string }).id);
		const playlist = library.getPlaylist(id);
		if (!playlist) return reply.code(404).send({ error: 'Playlist not found' });
		const items = library.playlistItems(id).map((i) => ({
			title: i.track.title,
			artist: i.track.artist,
			provider: i.track.provider,
			url: i.track.originalUrl,
			durationSec: i.track.durationSec,
		}));
		reply.header('content-disposition', `attachment; filename="cadence-playlist-${id}.json"`);
		return { name: playlist.name, exportedAt: Date.now(), items };
	});

	app.post('/api/playlists/import', { preHandler: [requirePermission('playlist.create')] }, async (req) => {
		const body = (req.body ?? {}) as { name?: string; items?: { url?: string; title?: string; artist?: string }[]; shuffle?: boolean; raw?: string };
		let items = body.items ?? [];
		if (!items.length && body.raw) {
			items = body.raw
				.split(/\r?\n/)
				.map((l) => l.trim())
				.filter((l) => l.length > 0 && !l.startsWith('#'))
				.map((l) => ({ url: l }));
		}
		if (!body.name || items.length === 0) throw httpError(400, 'name and items required');
		const playlist = library.createPlaylist(body.name, null, req.auth.actor!.userId ?? null);
		const tracks = await resolveMany(items.slice(0, 200).map((i) => i.url ?? '').filter(Boolean));
		library.addPlaylistItems(playlist.id, shuffleIf(tracks, body.shuffle), req.auth.actor!.name);
		return { playlist, added: tracks.length };
	});

	// ---- radio ---------------------------------------------------------------

	app.get('/api/radio/stations', { preHandler: [requirePermission('radio.stop')] }, async () => library.stations());
	app.post('/api/radio/stations', { preHandler: [requirePermission('radio.manage')] }, async (req) => {
		const body = (req.body ?? {}) as { name?: string; url?: string; homepage?: string; genre?: string };
		if (!body.name || !body.url || !/^https?:\/\//.test(body.url)) {
			throw httpError(400, 'name and http(s) url required');
		}
		return library.addStation({ name: body.name, url: body.url, homepage: body.homepage, genre: body.genre });
	});
	app.patch('/api/radio/stations/:id', { preHandler: [requirePermission('radio.manage')] }, async (req, reply) => {
		const id = Number((req.params as { id: string }).id);
		const body = (req.body ?? {}) as { name?: string; url?: string; homepage?: string | null; genre?: string | null; enabled?: boolean };
		if (!library.stations().some((s) => s.id === id)) return reply.code(404).send({ error: 'Station not found' });
		library.updateStation(id, body);
		return { ok: true };
	});
	app.delete('/api/radio/stations/:id', { preHandler: [requirePermission('radio.manage')] }, async (req, reply) => {
		const id = Number((req.params as { id: string }).id);
		if (!library.stations().some((s) => s.id === id)) return reply.code(404).send({ error: 'Station not found' });
		library.deleteStation(id);
		return { ok: true };
	});
	app.post('/api/radio/stations/reorder', { preHandler: [requirePermission('radio.manage')] }, async (req) => {
		const body = (req.body ?? {}) as { orderedIds?: number[] };
		if (!Array.isArray(body.orderedIds)) throw httpError(400, 'orderedIds required');
		library.reorderStations(body.orderedIds);
		return { ok: true };
	});
	app.post('/api/radio/start', { preHandler: [requirePermission('radio.manage')] }, async (req) => {
		const body = (req.body ?? {}) as { stationId?: number };
		const station = library.stations().find((s) => s.id === body.stationId);
		if (!station) throw httpError(404, 'Station not found');
		playback.startRadio(station);
		return hub.snapshot().playback;
	});
	app.post('/api/radio/stop', { preHandler: [requirePermission('radio.stop')] }, async () => {
		playback.stopRadio(true);
		return hub.snapshot().playback;
	});

	// ---- history -----------------------------------------------------------

	app.get('/api/history', { preHandler: [requirePermission('history.view')] }, async (req) => {
		const q = req.query as { limit?: string; offset?: string };
		return library.history(Math.min(Number(q.limit ?? 50), 500), Math.max(Number(q.offset ?? 0), 0));
	});

	// ---- settings -------------------------------------------------------------

	app.get('/api/settings', { preHandler: [requirePermission('settings.view')] }, async (req) => {
		const values = config.get();
		const canEdit = Boolean(req.auth.permissions.has('settings.edit'));
		// Secret values are only exposed to users who can edit them.
		const redacted = structuredClone(values);
		if (!canEdit) {
			for (const section of SETTINGS_SCHEMA) {
				for (const field of section.fields) {
					if (field.type === 'secret') {
						// deno-lint-ignore no-explicit-any
						(redacted as any)[section.id][field.key] = '';
					}
				}
			}
		}
		return { schema: SETTINGS_SCHEMA, values: redacted, envPinned: config.getEnvPinned(), canEdit };
	});

	app.put('/api/settings/:section', { preHandler: [requirePermission('settings.edit')] }, async (req, reply) => {
		const { section } = req.params as { section: string };
		const body = (req.body ?? {}) as { values?: Record<string, unknown>; confirmReconnect?: boolean };
		if (!body.values) throw httpError(400, 'values required');
		// Proxy fields need the stronger permission.
		const proxyKeys = Object.keys(body.values).some((k) => k === 'enabled' || k === 'host' || k === 'port' || k === 'protocol' || k === 'username' || k === 'password' || k === 'sourceOverrides');
		if (section === 'proxy' && proxyKeys && !req.auth.permissions.has('proxy.edit')) {
			return reply.code(403).send({ error: 'Missing permission: proxy.edit' });
		}
		try {
			const changes = config.setValues(section as never, body.values);
			hub.broadcastActivity('settings', `Settings changed: ${section}.${changes.map((c) => c.key).join(', ')}`, req.auth.actor?.name);
			const requiresReconnect = changes.some((c) => c.requiresReconnect);
			if (requiresReconnect && body.confirmReconnect) {
				void connection.reconnect();
			}
			return { ok: true, applied: changes.map((c) => c.key), requiresReconnect };
		} catch (err) {
			return reply.code(400).send({ error: err instanceof Error ? err.message : String(err) });
		}
	});

	app.post('/api/settings/reconnect', { preHandler: [requirePermission('settings.edit')] }, async () => {
		await connection.reconnect();
		return { ok: true };
	});

	/** Import a TeamSpeak identity string (export/import on the Settings page). */
	app.put('/api/settings/identity', { preHandler: [requirePermission('settings.edit')] }, async (req) => {
		const body = (req.body ?? {}) as { identity?: string };
		if (!body.identity || !/^\d+V[A-Za-z0-9+/=]+$/.test(body.identity)) {
			throw httpError(400, 'identity must be a TeamSpeak identity string (counterVbase64key)');
		}
		config.setValues('identity', { identity: body.identity });
		hub.broadcastActivity('settings', 'Bot identity replaced', req.auth.actor?.name);
		return { ok: true, note: 'Reconnect to use the new identity' };
	});

	app.get('/api/commands', { preHandler: [requirePermission('settings.view')] }, async () => ({
		names: COMMAND_NAMES,
		aliases: config.get().chatcommands.aliases,
		permissions: config.get().chatcommands.commandPermissions,
	}));

	app.put('/api/commands/aliases', { preHandler: [requirePermission('settings.edit')] }, async (req) => {
		const body = (req.body ?? {}) as { aliases?: Record<string, string> };
		if (!body.aliases) throw httpError(400, 'aliases required');
		for (const [cmd, alias] of Object.entries(body.aliases)) {
			if (!COMMAND_NAMES.includes(cmd)) throw httpError(400, `Unknown command: ${cmd}`);
			if (!/^[a-z0-9]{1,16}$/i.test(alias)) throw httpError(400, `Invalid alias: ${alias}`);
		}
		config.setValues('chatcommands', { aliases: body.aliases });
		return { ok: true };
	});

	app.put('/api/commands/permissions', { preHandler: [requirePermission('settings.edit')] }, async (req) => {
		const body = (req.body ?? {}) as { permissions?: Record<string, string> };
		if (!body.permissions) throw httpError(400, 'permissions required');
		for (const [cmd, role] of Object.entries(body.permissions)) {
			if (!COMMAND_NAMES.includes(cmd)) throw httpError(400, `Unknown command: ${cmd}`);
			const known = ROLE_ORDER.includes(role as never) || Boolean(users.customRoles().some((r) => r.id === role));
			if (!known) throw httpError(400, `Unknown role: ${role}`);
		}
		config.setValues('chatcommands', { commandPermissions: body.permissions });
		return { ok: true };
	});

	// ---- provider priority (drag & drop) --------------------------------------

	app.put('/api/providers/priority', { preHandler: [requirePermission('settings.edit')] }, async (req) => {
		const body = (req.body ?? {}) as { priority?: string[] };
		const valid = ['youtube', 'soundcloud', 'direct', 'radio'];
		if (!Array.isArray(body.priority) || body.priority.some((p) => !valid.includes(p))) {
			throw httpError(400, `priority must be a permutation of ${valid.join(', ')}`);
		}
		config.setValues('providers', { priority: body.priority });
		return { ok: true };
	});

	// ---- users / roles / mappings ---------------------------------------------

	app.get('/api/permissions', { preHandler: [requirePermission('settings.view')] }, async () => ({
		permissions: ALL_PERMISSIONS.map((id) => ({ id, label: PERMISSION_LABELS[id] })),
		rolePresets: ROLE_PRESETS,
		customRoles: users.customRoles(),
	}));

	app.get('/api/users', { preHandler: [requirePermission('users.manage')] }, async () => ({
		users: users.list(),
		sessions: users.listSessions(),
	}));

	app.post('/api/users', { preHandler: [requirePermission('users.manage')] }, async (req) => {
		const body = (req.body ?? {}) as { username?: string; password?: string; role?: string; customPermissions?: string[] };
		if (!body.username || !/^[a-zA-Z0-9_.-]{2,32}$/.test(body.username)) {
			throw httpError(400, 'Invalid username (2-32 chars, alphanumeric)');
		}
		if (!body.password || body.password.length < 8) throw httpError(400, 'Password must be at least 8 characters');
		if (users.find(body.username)) throw httpError(409, 'Username already exists');
		const validRole = ROLE_ORDER.includes(body.role as never) || users.customRoles().some((r) => r.id === body.role);
		if (!validRole) throw httpError(400, `Unknown role: ${body.role}`);
		const user = users.create(
			body.username,
			hashPassword(body.password),
			body.role as RoleId,
			(body.customPermissions as Permission[]) ?? null,
		);
		return { id: user.id, username: user.username, role: user.role };
	});

	app.patch('/api/users/:id', { preHandler: [requirePermission('users.manage')] }, async (req, reply) => {
		const id = Number((req.params as { id: string }).id);
		const user = users.findById(id);
		if (!user) return reply.code(404).send({ error: 'User not found' });
		const body = (req.body ?? {}) as { password?: string; role?: string; customPermissions?: string[] | null; enabled?: boolean };
		if (body.password && body.password.length < 8) throw httpError(400, 'Password must be at least 8 characters');
		if (body.role) {
			const validRole = ROLE_ORDER.includes(body.role as never) || users.customRoles().some((r) => r.id === body.role);
			if (!validRole) throw httpError(400, `Unknown role: ${body.role}`);
		}
		users.update(id, {
			passwordHash: body.password ? hashPassword(body.password) : undefined,
			role: body.role as RoleId | undefined,
			customPermissions: (body.customPermissions as Permission[] | null | undefined) ?? undefined,
			enabled: body.enabled,
		});
		return { ok: true };
	});

	app.delete('/api/users/:id', { preHandler: [requirePermission('users.manage')] }, async (req, reply) => {
		const id = Number((req.params as { id: string }).id);
		if (id === req.auth.actor?.userId) return reply.code(400).send({ error: 'You cannot delete yourself' });
		if (!users.findById(id)) return reply.code(404).send({ error: 'User not found' });
		users.delete(id);
		return { ok: true };
	});

	app.get('/api/ts3-mappings', { preHandler: [requirePermission('users.manage')] }, async () => ({
		uidMaps: users.listTs3Maps(),
		groupMaps: users.getGroupMaps(),
	}));

	app.put('/api/ts3-mappings/uid', { preHandler: [requirePermission('users.manage')] }, async (req) => {
		const body = (req.body ?? {}) as { uid?: string; role?: string | null; displayName?: string | null; customPermissions?: string[] | null };
		if (!body.uid) throw httpError(400, 'uid required');
		users.setTs3Map(body.uid, {
			role: (body.role as RoleId | null | undefined) ?? null,
			displayName: body.displayName ?? null,
			customPermissions: (body.customPermissions as Permission[] | null | undefined) ?? null,
		});
		return { ok: true };
	});

	app.delete('/api/ts3-mappings/uid/:uid', { preHandler: [requirePermission('users.manage')] }, async (req) => {
		const { uid } = req.params as { uid: string };
		users.deleteTs3Map(uid);
		return { ok: true };
	});

	app.put('/api/ts3-mappings/group', { preHandler: [requirePermission('users.manage')] }, async (req) => {
		const body = (req.body ?? {}) as { groupId?: number; role?: string | null };
		if (typeof body.groupId !== 'number') throw httpError(400, 'groupId required');
		if (body.role) {
			const valid = ROLE_ORDER.includes(body.role as never) || users.customRoles().some((r) => r.id === body.role);
			if (!valid) throw httpError(400, `Unknown role: ${body.role}`);
		}
		users.setGroupMap(body.groupId, (body.role as RoleId | null) ?? null);
		return { ok: true };
	});

	app.post('/api/roles', { preHandler: [requirePermission('users.manage')] }, async (req) => {
		const body = (req.body ?? {}) as { id?: string; name?: string; permissions?: string[] };
		if (!body.id || !/^[\w-]{1,32}$/.test(body.id) || !body.name) throw httpError(400, 'id and name required');
		const perms = (body.permissions ?? []).filter((p): p is Permission => ALL_PERMISSIONS.includes(p as Permission));
		users.saveCustomRole(body.id, body.name, perms);
		return { ok: true };
	});

	app.delete('/api/roles/:id', { preHandler: [requirePermission('users.manage')] }, async (req) => {
		const { id } = req.params as { id: string };
		users.deleteCustomRole(id);
		return { ok: true };
	});

	// ---- proxy ----------------------------------------------------------------

	app.get('/api/proxy', { preHandler: [requirePermission('proxy.view')] }, async () => {
		const status = proxy.getStatus();
		return {
			...status,
			sourceCounters: proxy.getSourceCounters(),
			persisted: runtime.loadProxyState(),
		};
	});

	app.post('/api/proxy/test', { preHandler: [requirePermission('proxy.test')] }, async (req) => {
		const body = (req.body ?? {}) as { url?: string };
		const result = await proxy.testConnection(body.url);
		hub.broadcastActivity('proxy', `Proxy test ${result.ok ? 'succeeded' : `failed: ${result.error}`}`, req.auth.actor?.name);
		return result;
	});

	app.get('/api/proxy/logs', { preHandler: [requirePermission('proxy.view')] }, async () => {
		return {
			entries: deps.logger.tail({ components: ['proxy', 'ytdlp', 'media', 'resolver'], limit: 200 }),
		};
	});

	// ---- logs ------------------------------------------------------------------

	app.get('/api/logs', { preHandler: [requirePermission('logs.view')] }, async (req) => {
		const q = req.query as { levels?: string; components?: string; search?: string; limit?: string };
		return {
			entries: deps.logger.tail({
				levels: q.levels ? (q.levels.split(',') as never) : undefined,
				components: q.components ? q.components.split(',') : undefined,
				search: q.search,
				limit: Math.min(Number(q.limit ?? 200), 1000),
			}),
		};
	});

	// ---- network diagnostics ----------------------------------------------------

	app.post('/api/diagnostics/network', { preHandler: [requirePermission('proxy.test')] }, async () => {
		const result: Record<string, unknown> = {};
		// 1. Media plane through the proxy?
		const before = proxy.getStatus().requests;
		const test = await proxy.testConnection();
		result.mediaThroughProxy = {
			ok: test.ok,
			latencyMs: test.latencyMs,
			error: test.error,
			requestsBefore: before,
			requestsAfter: proxy.getStatus().requests,
			proxyEnabled: proxy.getStatus().enabled,
		};
		// 2. Sidecar environment contains no proxy variables.
		const envVars = connection.client?.getProxyEnvVars() ?? null;
		result.sidecarEnv = {
			running: connection.client?.ready ?? false,
			pid: connection.client?.pid ?? null,
			proxyEnvVars: envVars,
			clean: envVars !== null && envVars.length === 0,
		};
		// 3. TeamSpeak connection independent of the media proxy?
		result.ts3Independent = {
			connected: connection.state.connected,
			host: connection.state.host,
			note: 'TeamSpeak networking runs in the sidecar process with no proxy code or variables',
		};
		// 4. Fail-closed verification is covered by the automated test
		//    suite (tests/network-isolation.test.ts).
		return result;
	});

	// ---- artwork proxy (media plane for thumbnails) ------------------------------

	const artworkCache = new Map<string, { data: Buffer; type: string; at: number }>();
	app.get('/api/artwork', { preHandler: [requirePermission('queue.add')] }, async (req, reply) => {
		const url = (req.query as { url?: string }).url;
		if (!url) return reply.code(400).send({ error: 'url required' });
		const cached = artworkCache.get(url);
		if (cached && Date.now() - cached.at < 30 * 60_000) {
			reply.header('content-type', cached.type);
			reply.header('cache-control', 'private, max-age=1800');
			return cached.data;
		}
		try {
			const res = await proxy.fetch(url, { source: 'artwork', timeoutMs: 10_000 });
			const data = Buffer.from(await res.arrayBuffer());
			if (data.length > 5 * 1024 * 1024) return reply.code(400).send({ error: 'Image too large' });
			const type = res.headers.get('content-type') ?? 'image/jpeg';
			artworkCache.set(url, { data, type, at: Date.now() });
			if (artworkCache.size > 200) {
				const oldest = artworkCache.keys().next().value;
				if (oldest) artworkCache.delete(oldest);
			}
			reply.header('content-type', type);
			reply.header('cache-control', 'private, max-age=1800');
			return data;
		} catch (err) {
			return reply.code(502).send({ error: err instanceof Error ? err.message : String(err) });
		}
	});

	// ---- backup ---------------------------------------------------------------

	app.get('/api/backup/export', { preHandler: [requirePermission('backup.manage')] }, async (_req, reply) => {
		const bundle = await buildBackupBundle(deps);
		reply.header('content-disposition', `attachment; filename="cadence-backup-${new Date().toISOString().slice(0, 10)}.json"`);
		return bundle;
	});

	app.post('/api/backup/restore', { preHandler: [requirePermission('backup.manage')] }, async (req, reply) => {
		const bundle = req.body as BackupBundle;
		if (!bundle || bundle.cadence !== true) {
			return reply.code(400).send({ error: 'Not a Cadence backup bundle' });
		}
		try {
			const result = await restoreBackupBundle(bundle, deps);
			hub.broadcastActivity('backup', 'Backup restored');
			return result;
		} catch (err) {
			return reply.code(400).send({ error: err instanceof Error ? err.message : String(err) });
		}
	});

	async function resolveMany(urls: string[]): Promise<Awaited<ReturnType<typeof resolveOne>>[]> {
		const tracks = [];
		for (const url of urls) {
			try {
				tracks.push(await resolveOne(url));
			} catch (err) {
				if (err instanceof MediaError && err.code === 'SSRF_BLOCKED') throw err;
				// Skip unresolvable entries.
			}
		}
		return tracks;
	}

	async function resolveOne(url: string) {
		hub.addProviderCall();
		const resolution = await resolver.resolveRequest(url);
		if (resolution.kind !== 'track') throw new MediaError('NOT_FOUND', `Could not resolve ${url}`);
		return resolution.track;
	}

	function canManagePlaylist(req: { auth: { permissions: Set<Permission>; actor: { userId?: number } | null } }, ownerUserId: number | null): boolean {
		if (req.auth.permissions.has('playlist.manageAny')) return true;
		if (ownerUserId === null) return false;
		return ownerUserId === req.auth.actor?.userId;
	}
}

function shuffleIf<T>(list: T[], shuffle: boolean | undefined): T[] {
	if (!shuffle) return list;
	const copy = [...list];
	for (let i = copy.length - 1; i > 0; i -= 1) {
		const j = Math.floor(Math.random() * (i + 1));
		[copy[i], copy[j]] = [copy[j]!, copy[i]!];
	}
	return copy;
}

function readCookie(req: { headers: { cookie?: string } }): string | null {
	const header = req.headers.cookie;
	if (!header) return null;
	for (const part of header.split(';')) {
		const [name, ...rest] = part.trim().split('=');
		if (name === 'cadence_session') return decodeURIComponent(rest.join('='));
	}
	return null;
}
