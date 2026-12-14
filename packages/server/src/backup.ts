import type { ApiDeps } from './routes.js';
import type { Settings } from '@cadence/shared';
import { readFileSync, writeFileSync, existsSync } from 'node:fs';
import { join } from 'node:path';

/** A portable backup bundle: everything except sessions/cache. */
export interface BackupBundle {
	cadence: true;
	version: number;
	exportedAt: number;
	settings: Settings;
	identity: string | null;
	users: { username: string; role: string; customPermissions: string[] | null }[];
	groupMaps: { groupId: number; role: string }[];
	uidMaps: { uid: string; role: string | null; displayName: string | null; customPermissions: string[] | null }[];
	customRoles: { id: string; name: string; permissions: string[] }[];
	playlists: {
		name: string;
		ownerUid: string | null;
		items: { title: string; artist: string | null; provider: string; url: string; durationSec: number | null }[];
	}[];
	radioStations: { name: string; url: string; homepage: string | null; genre: string | null; enabled: boolean }[];
	history: { title: string; provider: string; url: string; playedAt: number }[];
}

export async function buildBackupBundle(deps: ApiDeps): Promise<BackupBundle> {
	const { library, users, config, dataDir } = deps;
	const playlists = library.listPlaylists().map((p) => ({
		name: p.name,
		ownerUid: p.ownerUid,
		items: library.playlistItems(p.id).map((i) => ({
			title: i.track.title,
			artist: i.track.artist ?? null,
			provider: i.track.provider,
			url: i.track.originalUrl,
			durationSec: i.track.durationSec ?? null,
		})),
	}));
	let identity: string | null = null;
	const identityPath = join(dataDir, 'identity.txt');
	if (existsSync(identityPath)) {
		identity = readFileSync(identityPath, 'utf8').trim();
	}
	return {
		cadence: true,
		version: 1,
		exportedAt: Date.now(),
		settings: structuredClone(config.get()),
		identity,
		users: users.list().map((u) => ({ username: u.username, role: u.role, customPermissions: u.customPermissions })),
		groupMaps: users.getGroupMaps(),
		uidMaps: users.listTs3Maps().map((m) => ({
			uid: m.uid,
			role: m.role,
			displayName: m.displayName,
			customPermissions: m.customPermissions,
		})),
		customRoles: users.customRoles(),
		playlists,
		radioStations: library.stations().map((s) => ({
			name: s.name,
			url: s.url,
			homepage: s.homepage ?? null,
			genre: s.genre ?? null,
			enabled: s.enabled,
		})),
		history: library.history(200).map((h) => ({ title: h.title, provider: h.provider, url: h.originalUrl, playedAt: h.playedAt })),
	};
}

/**
 * Restore a bundle. Settings are applied section by section (validation
 * errors are collected, not fatal); playlists and stations are appended.
 * User passwords are NOT included in bundles — accounts keep their
 * current passwords.
 */
export async function restoreBackupBundle(bundle: BackupBundle, deps: ApiDeps): Promise<{ ok: boolean; errors: string[]; restored: { playlists: number; stations: number } }> {
	const { library, users, config, dataDir, events } = deps;
	const errors: string[] = [];
	// Settings.
	for (const section of Object.keys(bundle.settings ?? {}) as (keyof Settings)[]) {
		try {
			config.setValues(section, bundle.settings[section]);
		} catch (err) {
			errors.push(`settings.${String(section)}: ${err instanceof Error ? err.message : String(err)}`);
		}
	}
	// Identity.
	if (bundle.identity) {
		try {
			writeFileSync(join(dataDir, 'identity.txt'), `${bundle.identity}\n`, { mode: 0o600 });
		} catch (err) {
			errors.push(`identity: ${err instanceof Error ? err.message : String(err)}`);
		}
	}
	// Users without passwords: create missing accounts with a random
	// password the operator must reset.
	for (const user of bundle.users ?? []) {
		if (users.find(user.username)) continue;
		try {
			users.create(user.username, `!restored-${Math.random().toString(36).slice(2)}`, user.role, (user.customPermissions ?? null) as never);
			errors.push(`user ${user.username}: restored without password — set a new one`);
		} catch (err) {
			errors.push(`user ${user.username}: ${err instanceof Error ? err.message : String(err)}`);
		}
	}
	for (const map of bundle.groupMaps ?? []) users.setGroupMap(map.groupId, map.role);
	for (const map of bundle.uidMaps ?? []) {
		users.setTs3Map(map.uid, { role: map.role, displayName: map.displayName, customPermissions: (map.customPermissions ?? null) as never });
	}
	for (const role of bundle.customRoles ?? []) users.saveCustomRole(role.id, role.name, role.permissions as never);
	// Playlists + stations are appended.
	let playlistCount = 0;
	for (const playlist of bundle.playlists ?? []) {
		try {
			const created = library.createPlaylist(playlist.name, playlist.ownerUid, null);
			library.addPlaylistItems(
				created.id,
				playlist.items.map((i) => ({
					title: i.title,
					artist: i.artist ?? undefined,
					provider: i.provider,
					originalUrl: i.url,
					durationSec: i.durationSec ?? undefined,
				})),
				null,
			);
			playlistCount += 1;
		} catch (err) {
			errors.push(`playlist ${playlist.name}: ${err instanceof Error ? err.message : String(err)}`);
		}
	}
	let stationCount = 0;
	for (const station of bundle.radioStations ?? []) {
		try {
			const created = library.addStation({
				name: station.name,
				url: station.url,
				homepage: station.homepage ?? undefined,
				genre: station.genre ?? undefined,
			});
			library.updateStation(created.id, { enabled: station.enabled });
			stationCount += 1;
		} catch (err) {
			errors.push(`station ${station.name}: ${err instanceof Error ? err.message : String(err)}`);
		}
	}
	events.emit('settings:changed', { section: 'proxy' });
	return { ok: errors.length === 0, errors, restored: { playlists: playlistCount, stations: stationCount } };
}
