import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { Db, EventBus, ConfigManager, RuntimeStore, UserStore, LibraryStore, hashPassword, verifyPassword } from '@cadence/core';
import { PermissionManager } from '@cadence/core';
import { QueueManager, QueueError } from '@cadence/playback';
import { titleSimilarity, scoreMatch, isPlausibleSameTrack, durationSimilarity } from '../packages/media/src/match.js';
import { detectSource, isUrl } from '../packages/media/src/detect.js';
import { assertSafeMediaUrl, isPrivateAddress } from '../packages/media/src/ssrf.js';
import { validateSettingValue, SETTINGS_SCHEMA } from '../packages/shared/src/settings-schema.js';
import { DEFAULT_SETTINGS, ENV_SETTING_MAP } from '../packages/shared/src/settings.js';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Readable } from 'node:stream';
import { IcyDemuxer, parseIcyTitle } from '../packages/media/src/icy.js';

let tmpDir: string;
beforeAll(() => {
	tmpDir = mkdtempSync(join(tmpdir(), 'cadence-unit-'));
});
afterAll(() => rmSync(tmpDir, { recursive: true, force: true }));

function makeConfig(env: Record<string, string | undefined> = {}) {
	const db = new Db(tmpDir, `unit-${Date.now()}-${Math.random().toString(36).slice(2)}.db`);
	const events = new EventBus();
	const store = new RuntimeStore(db);
	const config = new ConfigManager(store, events, env);
	return { db, events, store, config };
}

describe('settings schema consistency', () => {
	it('every schema field exists in DEFAULT_SETTINGS with a matching type', () => {
		for (const section of SETTINGS_SCHEMA) {
			const values = DEFAULT_SETTINGS[section.id] as Record<string, unknown>;
			for (const field of section.fields) {
				expect(values, `${section.id}.${field.key} missing in defaults`).toHaveProperty(field.key);
				const value = values[field.key];
				switch (field.type) {
					case 'boolean':
						expect(typeof value).toBe('boolean');
						break;
					case 'number':
						expect(typeof value).toBe('number');
						break;
					case 'enum':
					case 'string':
					case 'secret':
					case 'text':
					case 'url':
						expect(typeof value).toBe('string');
						break;
					case 'json':
						expect(value).toBeDefined();
						break;
				}
			}
		}
	});

	it('validates enum, range and url fields', () => {
		expect(validateSettingValue('proxy', 'protocol', 'socks5h')).toBeNull();
		expect(validateSettingValue('proxy', 'protocol', 'bogus')).toBeTruthy();
		expect(validateSettingValue('teamspeak', 'port', 9987)).toBeNull();
		expect(validateSettingValue('teamspeak', 'port', 99999)).toBeTruthy();
		expect(validateSettingValue('proxy', 'testUrl', 'not a url')).toBeTruthy();
		expect(validateSettingValue('chatcommands', 'prefix', 'toolong')).toBeTruthy();
	});

	it('validates source override structure', () => {
		expect(
			validateSettingValue('proxy', 'sourceOverrides', {
				youtube: { enabled: true, protocol: 'socks5h', host: 'p.example', port: 1080 },
			}),
		).toBeNull();
		expect(
			validateSettingValue('proxy', 'sourceOverrides', {
				youtube: { enabled: true, protocol: 'nope', host: 'p.example', port: 1080 },
			}),
		).toBeTruthy();
	});

	it('env mapping keys point at real settings paths', () => {
		for (const [envName, { section, key }] of Object.entries(ENV_SETTING_MAP)) {
			expect(DEFAULT_SETTINGS, `${envName} → ${section}.${key}`).toHaveProperty(section);
			expect((DEFAULT_SETTINGS[section] as Record<string, unknown>)).toHaveProperty(key);
		}
	});
});

describe('config layering', () => {
	it('defaults → env seed → db with dashboard edits remaining editable', () => {
		const { db, store, events, config } = makeConfig({ CADENCE_TS3_HOST: 'env.example', CADENCE_TS3_PORT: '1234' });
		expect(config.get().teamspeak.host).toBe('env.example');
		expect(config.get().teamspeak.port).toBe(1234);
		expect(config.getEnvPinned()).toEqual([]);
		// Env-seeded values can still be edited in the dashboard and persist over env on reload.
		config.setValues('teamspeak', { host: 'other.example' });
		const reloaded = new ConfigManager(store, events, { CADENCE_TS3_HOST: 'env.example', CADENCE_TS3_PORT: '1234' });
		expect(reloaded.get().teamspeak.host).toBe('other.example');
		expect(reloaded.get().teamspeak.port).toBe(1234);
		db.close();
	});

	it('persists and reloads section values', () => {
		const { db, store, events } = makeConfig();
		const config = new ConfigManager(store, events, {});
		config.setValues('queue', { maxSize: 42 });
		const reloaded = new ConfigManager(store, events, {});
		expect(reloaded.get().queue.maxSize).toBe(42);
		db.close();
	});
});

describe('password hashing', () => {
	it('scrypt roundtrip + wrong password rejected', () => {
		const hash = hashPassword('correct horse battery staple');
		expect(verifyPassword('correct horse battery staple', hash)).toBe(true);
		expect(verifyPassword('wrong', hash)).toBe(false);
	});
});

describe('queue', () => {
	it('enforces limits, duplicates and positions', () => {
		const { db, events, store, config } = makeConfig();
		config.setValues('queue', { maxSize: 5, perUserLimit: 2, duplicates: 'reject' });
		const queue = new QueueManager(config, events, store);
		const alice = { name: 'Alice', uid: 'u1', origin: 'ts3' as const };
		queue.add({ title: 'A', provider: 'youtube', originalUrl: 'a' }, alice);
		queue.add({ title: 'B', provider: 'youtube', originalUrl: 'b' }, alice);
		expect(() => queue.add({ title: 'C', provider: 'youtube', originalUrl: 'c' }, alice)).toThrow(QueueError);
		const bob = { name: 'Bob', uid: 'u2', origin: 'ts3' as const };
		queue.add({ title: 'A2', provider: 'youtube', originalUrl: 'a2' }, bob);
		expect(() => queue.add({ title: 'A', provider: 'youtube', originalUrl: 'a' }, bob)).toThrow(/already queued/);
		expect(queue.length).toBe(3);
		// playnext inserts at the front.
		queue.add({ title: 'Front', provider: 'youtube', originalUrl: 'front' }, { name: 'Carol', uid: 'u3', origin: 'ts3' }, 1);
		expect(queue.list[0]!.track.title).toBe('Front');
		const removed = queue.remove(2);
		expect(removed.track.title).toBe('A');
		queue.move(1, 3);
		expect(queue.list[2]!.track.title).toBe('Front');
		const next = queue.takeNext();
		expect(next!.track.title).toBe('B');
		db.close();
	});
});

describe('permissions', () => {
	it('maps TS3 server groups to roles (most powerful wins)', () => {
		const { db, events, store, config, users } = (() => {
			const db = new Db(tmpDir, `perm-${Date.now()}-${Math.random().toString(36).slice(2)}.db`);
			const events = new EventBus();
			const store = new RuntimeStore(db);
			const config = new ConfigManager(store, events, {});
			const users = new UserStore(db);
			return { db, events, store, config, users };
		})();
		users.setGroupMap(10, 'dj');
		users.setGroupMap(11, 'moderator');
		const permissions = new PermissionManager(users, config);
		const actor = permissions.ts3Actor({ uid: 'xyz', nickname: 'Carol', serverGroups: [10, 11] });
		expect(actor.role).toBe('moderator');
		expect(permissions.has(actor, 'queue.manage')).toBe(true);
		expect(permissions.has(actor, 'users.manage')).toBe(false);
		// Per-uid override beats group mapping.
		users.setTs3Map('xyz', { role: 'listener' });
		const demoted = permissions.ts3Actor({ uid: 'xyz', nickname: 'Carol', serverGroups: [11] });
		expect(demoted.role).toBe('listener');
		db.close();
	});
});

describe('match scoring (fallback engine)', () => {
	it('identifies the same track across providers', () => {
		const target = { title: 'Never Gonna Give You Up', artist: 'Rick Astley', durationSec: 213 };
		const same = { title: 'Rick Astley - Never Gonna Give You Up (Official Video)', artist: 'RickAstleyVEVO', durationSec: 212 };
		const other = { title: 'Never Gonna Give You Up (Remix 2024)', artist: 'DJ X', durationSec: 320 };
		const scoreSame = scoreMatch(target, same);
		const scoreOther = scoreMatch(target, other);
		expect(scoreSame.confidence).toBeGreaterThan(0.75);
		expect(scoreSame.confidence).toBeGreaterThan(scoreOther.confidence);
		expect(isPlausibleSameTrack(scoreSame)).toBe(true);
	});

	it('never marks clearly different tracks as plausible', () => {
		const score = scoreMatch(
			{ title: 'Bohemian Rhapsody', artist: 'Queen', durationSec: 354 },
			{ title: 'Bohemian Like You', artist: 'The Dandy Warhols', durationSec: 210 },
		);
		expect(isPlausibleSameTrack(score)).toBe(false);
	});

	it('title similarity strips common noise', () => {
		expect(titleSimilarity('Song X (Official Music Video)', 'Song X')).toBeGreaterThan(0.8);
		expect(titleSimilarity('Song X [Lyrics]', 'song x')).toBeGreaterThan(0.85);
	});

	it('duration similarity handles unknowns neutrally', () => {
		expect(durationSimilarity(undefined, 100)).toBe(0.5);
		expect(durationSimilarity(100, 102)).toBe(1);
		expect(durationSimilarity(100, 200)).toBe(0);
	});
});

describe('URL auto-detection', () => {
	it('routes URLs to the right provider and text to search', () => {
		const enabled = { youtube: true, soundcloud: true, direct: true, radio: true, spotifyMetadata: true };
		expect(detectSource('https://www.youtube.com/watch?v=abc', enabled)).toEqual({ kind: 'provider', provider: 'youtube' });
		expect(detectSource('https://youtu.be/abc', enabled)).toEqual({ kind: 'provider', provider: 'youtube' });
		expect(detectSource('https://soundcloud.com/artist/track', enabled)).toEqual({ kind: 'provider', provider: 'soundcloud' });
		expect(detectSource('https://open.spotify.com/track/xyz', enabled)).toEqual({ kind: 'provider', provider: 'spotify' });
		expect(detectSource('https://example.com/song.mp3', enabled)).toEqual({ kind: 'provider', provider: 'direct' });
		expect(detectSource('https://example.com/radio.pls', enabled)).toEqual({ kind: 'provider', provider: 'radio' });
		expect(detectSource('artist - song', enabled)).toEqual({ kind: 'search', query: 'artist - song' });
		expect(isUrl('not a url')).toBe(false);
	});
});

describe('SSRF guard', () => {
	it('blocks private ranges and local hostnames', async () => {
		const guard = { allowPrivateNetworks: false, resolveDns: false };
		await expect(assertSafeMediaUrl('http://127.0.0.1/x', guard)).rejects.toMatchObject({ code: 'SSRF_BLOCKED' });
		await expect(assertSafeMediaUrl('http://192.168.1.10/x', guard)).rejects.toMatchObject({ code: 'SSRF_BLOCKED' });
		await expect(assertSafeMediaUrl('http://[::1]/x', guard)).rejects.toMatchObject({ code: 'SSRF_BLOCKED' });
		await expect(assertSafeMediaUrl('http://internal.local/x', guard)).rejects.toMatchObject({ code: 'SSRF_BLOCKED' });
		await expect(assertSafeMediaUrl('ftp://example.com/x', guard)).rejects.toMatchObject({ code: 'SSRF_BLOCKED' });
		await expect(assertSafeMediaUrl('http://user:pass@example.com/x', guard)).rejects.toMatchObject({ code: 'INVALID_URL' });
		await expect(assertSafeMediaUrl('http://example.com/x', guard)).resolves.toBeInstanceOf(URL);
	});

	it('recognizes all private ranges', () => {
		for (const ip of ['10.0.0.1', '172.16.0.1', '192.168.0.1', '127.0.0.1', '169.254.1.1', '100.64.0.1', '0.0.0.0', '::1', 'fd00::1', 'fe80::1']) {
			expect(isPrivateAddress(ip), ip).toBe(true);
		}
		for (const ip of ['8.8.8.8', '1.1.1.1', '2606:4700::1']) {
			expect(isPrivateAddress(ip), ip).toBe(false);
		}
	});
});

describe('ICY parsing', () => {
	it('parses StreamTitle and passes audio through', async () => {
		const meta = Buffer.alloc(48);
		Buffer.from("StreamTitle='Artist - Song';StreamUrl='x';\0").copy(meta);
		expect(parseIcyTitle(meta)).toBe('Artist - Song');
		const demux = new IcyDemuxer(4);
		const audio: Buffer[] = [];
		let title = '';
		demux.on('data', (c) => audio.push(c));
		demux.on('metadata', (t) => (title = t));
		// 4 bytes audio + 1 byte len (1 = 16 bytes) + 16 bytes metadata.
		const frame = Buffer.concat([Buffer.from([1, 2, 3, 4]), Buffer.from([Math.ceil(meta.length / 16)]), meta]);
		demux.write(frame);
		expect(audio[0]).toEqual(Buffer.from([1, 2, 3, 4]));
		expect(title).toBe('Artist - Song');
	});
});
