import type { Ts3Connection } from './connection.js';
import type { EventBus, ConfigManager, LibraryStore, UserStore } from '@cadence/core';
import { PermissionManager } from '@cadence/core';
import type { Actor, Permission, TrackMeta } from '@cadence/shared';
import type { PlaybackController, QueueManager } from '@cadence/playback';
import type { Resolver } from '@cadence/media';
import { QueueError } from '@cadence/playback';
import { logger } from '@cadence/core';

export interface ChatCommandDeps {
	connection: Ts3Connection;
	playback: PlaybackController;
	queue: QueueManager;
	library: LibraryStore;
	resolver: Resolver;
	permissions: PermissionManager;
	users: UserStore;
	config: ConfigManager;
	events: EventBus;
}

interface ChatMessage {
	from: { clientId: number; uid: string; nickname: string };
	targetMode: 'channel' | 'server' | 'client';
	text: string;
}

const COMMAND_PERMISSIONS: Record<string, Permission> = {
	play: 'queue.add',
	playnext: 'queue.add',
	pause: 'playback.control',
	resume: 'playback.control',
	stop: 'playback.control',
	skip: 'playback.control',
	previous: 'playback.control',
	seek: 'playback.control',
	repeat: 'playback.control',
	shuffle: 'playback.control',
	volume: 'playback.volume',
	nowplaying: 'queue.add',
	queue: 'queue.add',
	clear: 'queue.manage',
	remove: 'queue.manageOwn',
	move: 'queue.manage',
	search: 'queue.add',
	pick: 'queue.add',
	playlist: 'playlist.view',
	radio: 'radio.stop',
	vskip: 'queue.add',
	help: 'commands.help',
	ping: 'commands.help',
	history: 'history.view',
	stats: 'commands.admin',
	settings: 'commands.admin',
};

interface CommandDef {
	name: string;
	usage: string;
	description: string;
	run(args: string[], ctx: Ctx, actor: Actor): Promise<string> | string;
}

interface Ctx {
	deps: ChatCommandDeps;
	actor: Actor;
	message: ChatMessage;
	/** Per-user last search results for `!pick`. */
	lastSearch: Map<string, { handle: string; title: string; artist?: string }[]>;
}

/**
 * TeamSpeak chat command handler: prefix, aliases, per-user cooldowns,
 * permission checks and helpful responses. Both `!search`+`!pick` and
 * direct `!play <query>` flows are supported.
 */
export class ChatCommandHandler {
	private lastSearch = new Map<string, { handle: string; title: string; artist?: string }[]>();
	private cooldowns = new Map<string, number>();
	private readonly log = logger.component('cmd');

	constructor(private deps: ChatCommandDeps) {}

	handleMessage(message: ChatMessage): void {
		const prefix = this.deps.config.get().chatcommands.prefix;
		const text = message.text.trim();
		if (!text.startsWith(prefix)) return;
		const body = text.slice(prefix.length).trim();
		if (!body) return;
		const [rawName, ...args] = body.split(/\s+/);
		const name = this.resolveCommandName(rawName ?? '');
		if (!name) return;

		// The actor is the TS3 client; roles come from uid/group mappings.
		const client = this.deps.connection.state.channelClients.find((c) => c.uid === message.from.uid) ??
			this.deps.connection.listeners().find((c) => c.uid === message.from.uid);
		const actor = this.deps.permissions.ts3Actor({
			uid: message.from.uid,
			nickname: message.from.nickname,
			serverGroups: client?.serverGroups,
		});

		// Per-user cooldown.
		const cooldownSec = this.deps.config.get().chatcommands.cooldownSec;
		if (cooldownSec > 0) {
			const now = Date.now();
			const last = this.cooldowns.get(message.from.uid) ?? 0;
			if (now - last < cooldownSec * 1000) {
				this.reply(message, `Slow down a little (cooldown ${cooldownSec}s).`);
				return;
			}
			this.cooldowns.set(message.from.uid, now);
		}

		this.deps.connection.markInteraction();
		this.runCommand(name, args, actor, message).catch((err) => {
			this.log.error(`Command ${name} failed: ${err instanceof Error ? err.message : String(err)}`);
			this.reply(message, `Something went wrong: ${err instanceof Error ? err.message : String(err)}`);
		});
	}

	private resolveCommandName(raw: string): string | null {
		const lower = raw.toLowerCase();
		if (COMMANDS.has(lower)) return lower;
		const aliases = this.deps.config.get().chatcommands.aliases;
		for (const [cmd, alias] of Object.entries(aliases ?? {})) {
			if (alias.toLowerCase() === lower && COMMANDS.has(cmd)) return cmd;
		}
		return null;
	}

	private async runCommand(name: string, args: string[], actor: Actor, message: ChatMessage): Promise<void> {
		const def = COMMANDS.get(name)!;
		// Per-command role override.
		const roleOverride = this.deps.config.get().chatcommands.commandPermissions[name];
		if (roleOverride && roleOverride !== 'admin' && actor.role !== 'admin') {
			if (roleRank(actor.role) > roleRank(roleOverride)) {
				this.reply(message, `You need the "${roleOverride}" role for !${name}.`);
				return;
			}
		}
		const permission = COMMAND_PERMISSIONS[name] ?? 'queue.add';
		if (!this.deps.permissions.has(actor, permission)) {
			this.reply(message, `You don't have permission to use !${name} (role: ${actor.role}).`);
			return;
		}
		try {
			const out = await def.run(args, { deps: this.deps, actor, message, lastSearch: this.lastSearch }, actor);
			if (out) this.reply(message, out);
		} catch (err) {
			if (err instanceof QueueError) {
				this.reply(message, err.message);
				return;
			}
			throw err;
		}
	}

	private reply(message: ChatMessage, text: string): void {
		// Chunk long responses: TS3 chat has a message size limit.
		const limit = 800;
		for (let i = 0; i < text.length; i += limit) {
			this.deps.connection.sendChannelText(text.slice(i, i + limit));
		}
	}
}

function roleRank(role: string): number {
	const order = ['admin', 'moderator', 'dj', 'listener'];
	const idx = order.indexOf(role);
	return idx === -1 ? order.length : idx;
}

function formatTrack(track: TrackMeta | undefined): string {
	if (!track) return 'nothing';
	return `"${track.title}"${track.artist ? ` by ${track.artist}` : ''}`;
}

function parseTimeToSeconds(input: string): number | null {
	const m = /^(\d+):([0-5]?\d)$/.exec(input);
	if (m) {
		const min = Number(m[1]);
		const sec = Number(m[2] ?? '0');
		return min * 60 + sec;
	}
	if (/^\d+$/.test(input)) return Number(input);
	return null;
}

/** Resolve a play request (URL or search) and report what happens. */
async function playInput(deps: ChatCommandDeps, actor: Actor, input: string, position?: number): Promise<string> {
	const resolution = await deps.resolver.resolveRequest(input);
	switch (resolution.kind) {
		case 'track': {
			const meta = resolution.track;
			deps.queue.add(
				{
					title: meta.title,
					artist: meta.artist,
					durationSec: meta.durationSec,
					thumbnailUrl: meta.thumbnailUrl,
					provider: meta.provider,
					providerTrackId: meta.providerTrackId,
					originalUrl: meta.originalUrl,
					isLive: meta.isLive,
					substitutedFrom: meta.substitutedFrom,
				},
				{ name: actor.name, uid: actor.uid, origin: 'ts3' },
				position,
			);
			const from = meta.substitutedFrom
				? ` (fallback from ${meta.substitutedFrom}, match ${(meta.matchConfidence ?? 0).toFixed(2)})`
				: '';
			const where = position === 1 ? ' next' : '';
			return `Added${where} ${formatTrack(meta)}${from}.`;
		}
		case 'playlist': {
			if (resolution.tracks.length > 50) {
				return `That list has ${resolution.tracks.length} entries — add it as a playlist instead (dashboard).`;
			}
			for (const track of resolution.tracks) {
				try {
					deps.queue.add(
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
						{ name: actor.name, uid: actor.uid, origin: 'ts3' },
					);
				} catch {
					// Skip over limit/duplicates but keep the rest.
				}
			}
			return `Added ${resolution.tracks.length} tracks to the queue.`;
		}
		case 'search': {
			const group = resolution.results[0];
			if (!group) return 'No results.';
			return [
				`No direct track matched — search results (${group.provider}):`,
				...group.results.slice(0, 5).map((r, i) => `${i + 1}. ${formatTrack(r)}`),
				`Use ${deps.config.get().chatcommands.prefix}pick <number> to play one.`,
			].join('\n');
		}
		case 'offer': {
			return [
				`Playback failed: ${resolution.reason}.`,
				'Best alternatives:',
				...resolution.candidates.slice(0, 5).map((c, i) => `${i + 1}. ${formatTrack(c.result)} (match ${c.score.confidence.toFixed(2)})`),
				`Use ${deps.config.get().chatcommands.prefix}pick <number> to choose.`,
			].join('\n');
		}
		case 'error':
			return `Could not play that: ${resolution.message}`;
	}
}

const COMMANDS = new Map<string, CommandDef>();

function define(def: CommandDef): void {
	COMMANDS.set(def.name, def);
}

// ---- Playback ----
define({
	name: 'play',
	usage: 'play <url|search>',
	description: 'Play a URL (YouTube/SoundCloud/direct/radio) or search by name',
	async run(args, ctx) {
		if (args.length === 0) return 'Usage: !play <url or search text>';
		return playInput(ctx.deps, ctx.actor, args.join(' '));
	},
});
define({
	name: 'pause',
	usage: 'pause',
	description: 'Pause playback',
	run(_a, ctx) {
		ctx.deps.playback.pause();
		return 'Paused.';
	},
});
define({
	name: 'resume',
	usage: 'resume',
	description: 'Resume playback',
	run(_a, ctx) {
		ctx.deps.playback.resume();
		return 'Resumed.';
	},
});
define({
	name: 'stop',
	usage: 'stop',
	description: 'Stop playback and clear the current track',
	run(_a, ctx) {
		ctx.deps.playback.stop();
		return 'Stopped.';
	},
});
define({
	name: 'skip',
	usage: 'skip',
	description: 'Skip to the next track',
	run(_a, ctx) {
		ctx.deps.playback.skip(ctx.actor.name);
		return 'Skipping…';
	},
});
define({
	name: 'previous',
	usage: 'previous',
	description: 'Go back to the previous track',
	run(_a, ctx) {
		ctx.deps.playback.previous();
		return 'Going back…';
	},
});
define({
	name: 'seek',
	usage: 'seek <mm:ss|seconds>',
	description: 'Seek within the current track',
	run(args, ctx) {
		if (ctx.deps.playback.status === 'radio') return 'Cannot seek a live radio stream.';
		const sec = args[0] ? parseTimeToSeconds(args[0]) : null;
		if (sec === null) return 'Usage: !seek <mm:ss or seconds>';
		const duration = ctx.deps.playback.durationSec();
		if (duration !== undefined && sec > duration) return `The track is only ${Math.round(duration)}s long.`;
		ctx.deps.playback.seek(sec);
		return `Seeking to ${Math.floor(sec / 60)}:${String(Math.round(sec % 60)).padStart(2, '0')}.`;
	},
});
define({
	name: 'volume',
	usage: 'volume <0-150>',
	description: 'Set the volume',
	run(args, ctx) {
		const vol = Number(args[0]);
		if (!Number.isFinite(vol) || vol < 0 || vol > 150) return 'Usage: !volume <0-150>';
		ctx.deps.playback.setVolume(vol, ctx.actor.name);
		return `Volume: ${vol}%.`;
	},
});
define({
	name: 'nowplaying',
	usage: 'nowplaying',
	description: 'Show the current track and position',
	run(_a, ctx) {
		const pb = ctx.deps.playback;
		if (pb.radio) {
			return `📻 ${pb.radio.station.name}${pb.radioTitle ? ` — ${pb.radioTitle}` : ''}`;
		}
		if (!pb.now) return 'Nothing is playing.';
		const pos = Math.round(pb.positionSec());
		const dur = pb.now.item.track.durationSec;
		const posStr = `${Math.floor(pos / 60)}:${String(pos % 60).padStart(2, '0')}`;
		const durStr = dur ? ` / ${Math.floor(dur / 60)}:${String(Math.round(dur % 60)).padStart(2, '0')}` : '';
		return `▶ ${formatTrack(pb.now.item.track)} [${posStr}${durStr}] requested by ${pb.now.item.addedBy.name}`;
	},
});

// ---- Queue ----
define({
	name: 'queue',
	usage: 'queue',
	description: 'List the queue',
	run(_a, ctx) {
		const items = ctx.deps.queue.list;
		const now = ctx.deps.playback.now;
		if (items.length === 0 && !now) return 'The queue is empty.';
		const lines: string[] = [];
		if (now) lines.push(`Now: ${formatTrack(now.item.track)} [${now.item.addedBy.name}]`);
		items.slice(0, 15).forEach((item, i) => {
			lines.push(`${i + 1}. ${formatTrack(item.track)} [${item.addedBy.name}]`);
		});
		if (items.length > 15) lines.push(`…and ${items.length - 15} more.`);
		return lines.join('\n');
	},
});
define({
	name: 'clear',
	usage: 'clear',
	description: 'Clear the queue',
	run(_a, ctx) {
		ctx.deps.queue.clear(ctx.actor.name);
		return 'Queue cleared.';
	},
});
define({
	name: 'remove',
	usage: 'remove <position>',
	description: 'Remove a track from the queue',
	run(args, ctx) {
		const pos = Number(args[0]);
		if (!Number.isInteger(pos) || pos < 1) return 'Usage: !remove <position>';
		const item = ctx.deps.queue.list[pos - 1];
		if (!item) return `There is no track at position ${pos}.`;
		const isOwn = item.addedBy.uid === ctx.actor.uid;
		if (!isOwn && !ctx.deps.permissions.has(ctx.actor, 'queue.manage')) {
			return 'You can only remove your own tracks.';
		}
		ctx.deps.queue.remove(pos);
		return `Removed ${formatTrack(item.track)}.`;
	},
});
define({
	name: 'move',
	usage: 'move <from> <to>',
	description: 'Move a track within the queue',
	run(args, ctx) {
		const from = Number(args[0]);
		const to = Number(args[1]);
		if (!Number.isInteger(from) || !Number.isInteger(to)) return 'Usage: !move <from> <to>';
		ctx.deps.queue.move(from, to);
		return `Moved track ${from} to position ${to}.`;
	},
});
define({
	name: 'playnext',
	usage: 'playnext <url|search>',
	description: 'Add a track to the front of the queue',
	async run(args, ctx) {
		if (args.length === 0) return 'Usage: !playnext <url or search text>';
		return playInput(ctx.deps, ctx.actor, args.join(' '), 1);
	},
});
define({
	name: 'shuffle',
	usage: 'shuffle',
	description: 'Shuffle the queue',
	run(_a, ctx) {
		ctx.deps.queue.shuffle();
		return 'Queue shuffled.';
	},
});
define({
	name: 'repeat',
	usage: 'repeat <off|track|queue>',
	description: 'Set repeat mode',
	run(args, ctx) {
		const mode = (args[0] ?? '').toLowerCase();
		if (mode !== 'off' && mode !== 'track' && mode !== 'queue') return 'Usage: !repeat <off|track|queue>';
		ctx.deps.playback.setRepeat(mode);
		return `Repeat: ${mode}.`;
	},
});

// ---- Search ----
define({
	name: 'search',
	usage: 'search <query>',
	description: 'Search for tracks',
	async run(args, ctx) {
		if (args.length === 0) return 'Usage: !search <query>';
		const resolution = await ctx.deps.resolver.resolveRequest(args.join(' '));
		if (resolution.kind !== 'search') {
			return 'That looks like a URL — use !play <url>.';
		}
		const group = resolution.results[0];
		if (!group) return 'No results found.';
		ctx.lastSearch.set(ctx.actor.uid ?? ctx.actor.name, group.results.map((r) => ({ handle: r.handle, title: r.title, artist: r.artist })));
		return [`Search results (${group.provider}):`, ...group.results.slice(0, 5).map((r, i) => `${i + 1}. ${formatTrack(r)}`), 'Use !pick <number>.'].join('\n');
	},
});
define({
	name: 'pick',
	usage: 'pick <number>',
	description: 'Pick a search result to play',
	async run(args, ctx) {
		const n = Number(args[0]);
		if (!Number.isInteger(n)) return 'Usage: !pick <number>';
		const results = ctx.lastSearch.get(ctx.actor.uid ?? ctx.actor.name) ?? [];
		const chosen = results[n - 1];
		if (!chosen) return `No search result #${n}. Run !search first.`;
		const track = await ctx.deps.resolver.resolveSearchResultToTrack({
			title: chosen.title,
			artist: chosen.artist,
			provider: '',
			originalUrl: chosen.handle,
			handle: chosen.handle,
		});
		if (!track) return 'Could not resolve that result — try another one.';
		ctx.deps.queue.add(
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
			{ name: ctx.actor.name, uid: ctx.actor.uid, origin: 'ts3' },
		);
		return `Added ${formatTrack(track)}.`;
	},
});

// ---- Playlists ----
define({
	name: 'playlist',
	usage: 'playlist [save|load|delete|list] [name]',
	description: 'Manage playlists',
	async run(args, ctx) {
		const sub = (args[0] ?? 'list').toLowerCase();
		const name = args.slice(1).join(' ');
		const uid = ctx.actor.uid ?? '';
		switch (sub) {
			case 'list': {
				const all = ctx.deps.library.listPlaylists();
				if (all.length === 0) return 'No playlists saved yet.';
				return ['Playlists:', ...all.slice(0, 15).map((p) => `• ${p.name} (${p.ownerUid === uid ? 'yours' : 'shared'})`)].join('\n');
			}
			case 'save': {
				if (!name) return 'Usage: !playlist save <name>';
				if (!ctx.deps.permissions.has(ctx.actor, 'playlist.create')) return 'You cannot create playlists.';
				const existing = ctx.deps.library.listPlaylists().find((p) => p.name.toLowerCase() === name.toLowerCase());
				if (existing && existing.ownerUid !== uid && !ctx.deps.permissions.has(ctx.actor, 'playlist.manageAny')) {
					return 'A playlist with that name exists and is not yours.';
				}
				const playlist = existing ?? ctx.deps.library.createPlaylist(name, uid, null);
				const items = [...(ctx.deps.playback.now ? [ctx.deps.playback.now.item] : []), ...ctx.deps.queue.list];
				if (items.length === 0) return 'Nothing to save — the queue is empty.';
				ctx.deps.library.addPlaylistItems(
					playlist.id,
					items.map((i) => i.track),
					ctx.actor.name,
				);
				return `Saved playlist "${name}" with ${items.length} tracks.`;
			}
			case 'load': {
				if (!name) return 'Usage: !playlist load <name> [shuffle]';
				const playlist = ctx.deps.library.listPlaylists().find((p) => p.name.toLowerCase() === name.toLowerCase());
				if (!playlist) return `No playlist named "${name}".`;
				const items = ctx.deps.library.playlistItems(playlist.id);
				if (items.length === 0) return `Playlist "${name}" is empty.`;
				const shuffle = (args[args.length - 1] ?? '').toLowerCase() === 'shuffle';
				let list = items.map((i) => i.track);
				if (shuffle) {
					for (let i = list.length - 1; i > 0; i -= 1) {
						const j = Math.floor(Math.random() * (i + 1));
						[list[i], list[j]] = [list[j]!, list[i]!];
					}
				}
				let added = 0;
				for (const track of list) {
					try {
						ctx.deps.queue.add(track, { name: ctx.actor.name, uid: ctx.actor.uid, origin: 'ts3' });
						added += 1;
					} catch {
						/* over limit */
					}
				}
				return `Loaded ${added} tracks from "${name}"${shuffle ? ' (shuffled)' : ''}.`;
			}
			case 'delete': {
				if (!name) return 'Usage: !playlist delete <name>';
				const playlist = ctx.deps.library.listPlaylists().find((p) => p.name.toLowerCase() === name.toLowerCase());
				if (!playlist) return `No playlist named "${name}".`;
				const isOwner = playlist.ownerUid === uid;
				if (!isOwner && !ctx.deps.permissions.has(ctx.actor, 'playlist.manageAny')) return 'You can only delete your own playlists.';
				ctx.deps.library.deletePlaylist(playlist.id);
				return `Deleted playlist "${name}".`;
			}
			default:
				return 'Usage: !playlist [save|load|delete|list] [name]';
		}
	},
});

// ---- Radio ----
define({
	name: 'radio',
	usage: 'radio [list|stop|play <id>]',
	description: 'Internet radio control',
	run(args, ctx) {
		const sub = (args[0] ?? '').toLowerCase();
		const deps = ctx.deps;
		switch (sub) {
			case '': {
				const pb = deps.playback;
				if (pb.radio) return `📻 Now on radio: ${pb.radio.station.name}${pb.radioTitle ? ` — ${pb.radioTitle}` : ''}`;
				const stations = deps.library.stations().filter((s) => s.enabled);
				return stations.length
					? [`Radio stations:`, ...stations.slice(0, 10).map((s) => `${s.id}: ${s.name}`), 'Use !radio play <id> or !radio stop.'].join('\n')
					: 'No radio stations configured — add some in the dashboard.';
			}
			case 'list': {
				const stations = deps.library.stations();
				if (stations.length === 0) return 'No radio stations configured.';
				return ['Radio stations:', ...stations.slice(0, 15).map((s) => `${s.id}: ${s.name}${s.enabled ? '' : ' (disabled)'}`)].join('\n');
			}
			case 'stop': {
				if (!ctx.deps.permissions.has(ctx.actor, 'radio.stop') && !ctx.deps.permissions.has(ctx.actor, 'radio.manage')) {
					return 'You cannot stop the radio.';
				}
				deps.playback.stopRadio(true);
				return 'Radio stopped.';
			}
			case 'play': {
				if (!ctx.deps.permissions.has(ctx.actor, 'radio.manage')) return 'You cannot switch radio stations.';
				const id = Number(args[1]);
				if (!Number.isInteger(id)) return 'Usage: !radio play <station id>';
				const station = deps.library.stations().find((s) => s.id === id);
				if (!station) return `No station with id ${id} (see !radio list).`;
				deps.playback.startRadio(station);
				return `📻 Radio: ${station.name}`;
			}
			default:
				return 'Usage: !radio [list|stop|play <id>]';
		}
	},
});

// ---- Vote skip ----
define({
	name: 'vskip',
	usage: 'vskip',
	description: 'Vote to skip the current track',
	run(_a, ctx) {
		if (!ctx.actor.uid) return 'Vote-skip needs a TeamSpeak account.';
		const result = ctx.deps.playback.voteSkip({ uid: ctx.actor.uid, name: ctx.actor.name });
		switch (result.outcome) {
			case 'no-track':
				return 'Nothing is playing.';
			case 'not-allowed':
				return 'Vote-skip is disabled.';
			case 'skipped':
				return 'Vote-skip threshold reached — skipping!';
			default:
				return `Voted to skip (${result.votes}/${result.needed}).`;
		}
	},
});

// ---- General ----
define({
	name: 'help',
	usage: 'help [command]',
	description: 'Show commands',
	run(args, ctx) {
		if (args[0]) {
			const def = COMMANDS.get(args[0].toLowerCase());
			if (!def) return `Unknown command: ${args[0]}`;
			return `!${def.usage} — ${def.description}`;
		}
		const prefix = ctx.deps.config.get().chatcommands.prefix;
		return [
			`Cadence commands (${prefix}<command>):`,
			[...COMMANDS.values()].map((c) => `${c.usage} — ${c.description}`).slice(0, 24).map((l) => `${prefix}${l}`).join('\n'),
		].join('\n');
	},
});
define({
	name: 'ping',
	usage: 'ping',
	description: 'Check that the bot is alive',
	run() {
		return `🏓 Pong! (${new Date().toISOString().slice(11, 19)} UTC)`;
	},
});
define({
	name: 'history',
	usage: 'history',
	description: 'Recently played tracks',
	run(_a, ctx) {
		const entries = ctx.deps.library.history(10);
		if (entries.length === 0) return 'Nothing played yet.';
		return ['Recently played:', ...entries.map((e, i) => `${i + 1}. ${formatTrack(e)}`)].join('\n');
	},
});
define({
	name: 'stats',
	usage: 'stats',
	description: 'Bot statistics',
	run(_a, ctx) {
		const pb = ctx.deps.playback;
		const proxy = ctx.deps.config.get().proxy;
		return [
			`Cadence — uptime ${Math.round(process.uptime())}s`,
			`Queue: ${ctx.deps.queue.length} tracks, repeat ${pb.repeat}, volume ${pb.volume}%`,
			`Tracks played this session: ${pb.tracksPlayed}`,
			`Proxy: ${proxy.enabled ? `${proxy.protocol} ${proxy.host}:${proxy.port}` : 'disabled (media direct)'}`,
			`Listeners: ${ctx.deps.connection.listeners().length}`,
		].join('\n');
	},
});
define({
	name: 'settings',
	usage: 'settings',
	description: 'Show the current configuration summary',
	run(_a, ctx) {
		const s = ctx.deps.config.get();
		return [
			'Current configuration (editable in the web dashboard):',
			`• Nickname: ${s.general.nickname}`,
			`• Server: ${s.teamspeak.host}:${s.teamspeak.port}`,
			`• Proxy: ${s.proxy.enabled ? `${s.proxy.protocol} ${s.proxy.host}:${s.proxy.port}` : 'disabled'}`,
			`• Providers: ${[s.providers.youtube && 'YouTube', s.providers.soundcloud && 'SoundCloud', s.providers.direct && 'Direct', s.providers.radio && 'Radio', s.providers.spotifyMetadata && 'Spotify(metadata)'].filter(Boolean).join(', ')}`,
			`• Fallback: ${s.providers.fallbackEnabled ? `on (threshold ${s.providers.fallbackThreshold})` : 'off'}`,
			`• Auto-pause when alone: ${s.automation.pauseWhenAlone ? 'on' : 'off'}`,
		].join('\n');
	},
});

export const COMMAND_NAMES = [...COMMANDS.keys()];
