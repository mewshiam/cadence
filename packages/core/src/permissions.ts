import type { UserStore, UserRecord } from './storage/users.js';
import type { ConfigManager } from './config.js';
import { ROLE_ORDER } from '@cadence/shared';
import type { Actor, Permission, RoleId } from '@cadence/shared';

/**
 * Resolves actors (TeamSpeak clients, dashboard users) to roles and
 * permission sets. Sources, in priority order:
 *  1. per-UID / per-user overrides (role + extra permissions)
 *  2. TS3 server-group → role mapping (most powerful mapped role wins)
 *  3. configured default for unknown users (listener)
 */
export class PermissionManager {
	constructor(private users: UserStore, private config: ConfigManager) {}

	/** Actor for a TeamSpeak client. */
	ts3Actor(client: { uid: string; nickname: string; serverGroups?: number[] }): Actor {
		const s = this.config.get().permissions;
		const uidMap = this.users.getTs3Map(client.uid);
		let role: RoleId = s.unknownUserRole;
		if (uidMap?.role) role = uidMap.role;
		else if (client.serverGroups?.length) {
			const groupMaps = this.users.getGroupMaps();
			const mapped = client.serverGroups
				.map((gid) => groupMaps.find((m) => m.groupId === gid)?.role)
				.filter((r): r is RoleId => Boolean(r))
				.sort((a, b) => roleRank(a) - roleRank(b));
			if (mapped.length > 0) role = mapped[0]!;
		}
		return {
			name: uidMap?.displayName ?? client.nickname,
			uid: client.uid,
			serverGroups: client.serverGroups,
			role,
			origin: 'ts3',
		};
	}

	/** Actor for a dashboard user (null when unknown/disabled). */
	webActor(user: UserRecord | null): Actor | null {
		if (!user || !user.enabled) return null;
		return {
			name: user.username,
			username: user.username,
			userId: user.id,
			role: user.role,
			origin: 'web',
		};
	}

	/** The full permission set granted to an actor. */
	permissionsFor(actor: Actor | null): Set<Permission> {
		if (!actor) return new Set();
		const perms = new Set(this.users.rolePermissions(actor.role));
		if (actor.origin === 'ts3' && actor.uid) {
			const map = this.users.getTs3Map(actor.uid);
			for (const p of map?.customPermissions ?? []) perms.add(p);
		}
		if (actor.origin === 'web' && actor.userId) {
			const user = this.users.findById(actor.userId);
			for (const p of user?.customPermissions ?? []) perms.add(p);
		}
		return perms;
	}

	has(actor: Actor | null, permission: Permission): boolean {
		return this.permissionsFor(actor).has(permission);
	}

	/** Throws a descriptive error when the actor lacks the permission. */
	require(actor: Actor | null, permission: Permission): void {
		if (!this.has(actor, permission)) {
			throw new PermissionError(actor, permission);
		}
	}
}

export class PermissionError extends Error {
	constructor(actor: Actor | null, public permission: Permission) {
		super(
			actor
				? `${actor.name} (${actor.role}) lacks permission "${permission}"`
				: `Authentication required for "${permission}"`,
		);
		this.name = 'PermissionError';
	}
}

/** Lower rank = more powerful. Builtin roles first, custom roles last. */
function roleRank(role: RoleId): number {
	const idx = ROLE_ORDER.indexOf(role as (typeof ROLE_ORDER)[number]);
	return idx === -1 ? ROLE_ORDER.length : idx;
}
