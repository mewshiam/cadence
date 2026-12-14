/** Granular permissions. Roles are sets of these; custom roles are subsets. */
export type Permission =
	| 'playback.control' // play, pause, resume, stop, skip, previous, seek, repeat, shuffle
	| 'playback.volume' // volume changes
	| 'queue.add' // enqueue tracks / search & pick
	| 'queue.manage' // remove, move, clear, reorder other users' items
	| 'queue.manageOwn' // remove/move own queue items
	| 'playlist.view'
	| 'playlist.create' // create own playlists
	| 'playlist.manageOwn' // edit/delete own playlists
	| 'playlist.manageAny' // edit/delete anyone's playlists (admin imports etc.)
	| 'radio.manage' // add/remove stations, presets, start/stop radio
	| 'radio.stop' // stop the radio only (listener courtesy)
	| 'settings.view'
	| 'settings.edit'
	| 'proxy.view' // see proxy settings/status
	| 'proxy.edit' // change proxy settings
	| 'proxy.test' // run proxy/network diagnostics
	| 'users.manage' // create/edit dashboard users and TS3 mappings
	| 'bot.control' // connect/disconnect/restart bot instance
	| 'stats.view' // detailed statistics
	| 'history.view' // playback history
	| 'logs.view' // application logs
	| 'backup.manage' // export/import backup archives
	| 'commands.help' // use chat commands at all
	| 'commands.admin' // admin-ish chat commands (settings summary, stats)

export const ALL_PERMISSIONS: readonly Permission[] = [
	'playback.control',
	'playback.volume',
	'queue.add',
	'queue.manage',
	'queue.manageOwn',
	'playlist.view',
	'playlist.create',
	'playlist.manageOwn',
	'playlist.manageAny',
	'radio.manage',
	'radio.stop',
	'settings.view',
	'settings.edit',
	'proxy.view',
	'proxy.edit',
	'proxy.test',
	'users.manage',
	'bot.control',
	'stats.view',
	'history.view',
	'logs.view',
	'backup.manage',
	'commands.help',
	'commands.admin',
];

export const PERMISSION_LABELS: Record<Permission, string> = {
	'playback.control': 'Control playback (play/pause/skip/seek/repeat/shuffle)',
	'playback.volume': 'Change volume',
	'queue.add': 'Add tracks to the queue',
	'queue.manage': 'Manage the whole queue (remove/move/clear anything)',
	'queue.manageOwn': 'Remove/move own queue entries',
	'playlist.view': 'View playlists',
	'playlist.create': 'Create playlists',
	'playlist.manageOwn': 'Edit/delete own playlists',
	'playlist.manageAny': 'Manage all playlists',
	'radio.manage': 'Manage radio stations and Auto-DJ',
	'radio.stop': 'Stop radio playback',
	'settings.view': 'View settings',
	'settings.edit': 'Edit settings',
	'proxy.view': 'View proxy settings and status',
	'proxy.edit': 'Change proxy settings',
	'proxy.test': 'Run proxy and network diagnostics',
	'users.manage': 'Manage dashboard users and TS3 permission mappings',
	'bot.control': 'Connect/disconnect/restart the bot',
	'stats.view': 'View detailed statistics',
	'history.view': 'View playback history',
	'logs.view': 'View application logs',
	'backup.manage': 'Create and restore backups',
	'commands.help': 'Use chat commands',
	'commands.admin': 'Use administrative chat commands',
};

export type BuiltinRoleId = 'admin' | 'moderator' | 'dj' | 'listener';
export type RoleId = BuiltinRoleId | (string & {});

export const ROLE_PRESETS: Record<BuiltinRoleId, Permission[]> = {
	admin: [...ALL_PERMISSIONS],
	moderator: [
		'playback.control',
		'playback.volume',
		'queue.add',
		'queue.manage',
		'queue.manageOwn',
		'playlist.view',
		'playlist.create',
		'playlist.manageOwn',
		'playlist.manageAny',
		'radio.manage',
		'radio.stop',
		'settings.view',
		'proxy.view',
		'proxy.test',
		'stats.view',
		'history.view',
		'logs.view',
		'commands.help',
		'commands.admin',
	],
	dj: [
		'playback.control',
		'playback.volume',
		'queue.add',
		'queue.manageOwn',
		'playlist.view',
		'playlist.create',
		'playlist.manageOwn',
		'radio.manage',
		'radio.stop',
		'history.view',
		'commands.help',
	],
	listener: ['queue.add', 'queue.manageOwn', 'playlist.view', 'radio.stop', 'history.view', 'commands.help'],
};

export const ROLE_ORDER: BuiltinRoleId[] = ['admin', 'moderator', 'dj', 'listener'];

/** An actor performing an action: a TeamSpeak client or a dashboard user. */
export interface Actor {
	/** Display name. */
	name: string;
	/** TeamSpeak unique client id, when the actor is a TS3 user. */
	uid?: string;
	/** TeamSpeak database/servergroup ids (servergroup → role mapping). */
	serverGroups?: number[];
	/** Dashboard user id, when the actor is a web user. */
	userId?: number;
	/** Dashboard username. */
	username?: string;
	/** Effective role id. */
	role: RoleId;
	/** Where this actor came from. */
	origin: 'ts3' | 'web' | 'system';
}
