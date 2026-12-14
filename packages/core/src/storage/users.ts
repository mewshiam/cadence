import type { Db } from './db.js';
import { hashToken } from '../passwords.js';
import type { Permission, RoleId } from '@cadence/shared';
import { ALL_PERMISSIONS, ROLE_PRESETS } from '@cadence/shared';

export interface UserRecord {
	id: number;
	username: string;
	passwordHash: string;
	role: RoleId;
	customPermissions: Permission[] | null;
	enabled: boolean;
	createdAt: number;
	lastLoginAt: number | null;
}

export interface Ts3UidMapRecord {
	uid: string;
	role: RoleId | null;
	displayName: string | null;
	customPermissions: Permission[] | null;
}

export class UserStore {
	constructor(private db: Db) {}

	list(): Omit<UserRecord, 'passwordHash'>[] {
		const rows = this.db
			.prepare('SELECT id, username, role, custom_permissions, enabled, created_at, last_login_at FROM users ORDER BY id')
			.all() as Record<string, unknown>[];
		return rows.map((r) => ({
			id: r.id as number,
			username: r.username as string,
			role: r.role as RoleId,
			customPermissions: r.custom_permissions ? (JSON.parse(r.custom_permissions as string) as Permission[]) : null,
			enabled: Boolean(r.enabled),
			createdAt: r.created_at as number,
			lastLoginAt: (r.last_login_at as number | null) ?? null,
		}));
	}

	private rowToUser(r: Record<string, unknown>): UserRecord | null {
		if (!r) return null;
		return {
			id: r.id as number,
			username: r.username as string,
			passwordHash: r.password_hash as string,
			role: r.role as RoleId,
			customPermissions: r.custom_permissions
				? (JSON.parse(r.custom_permissions as string) as Permission[])
				: null,
			enabled: Boolean(r.enabled),
			createdAt: r.created_at as number,
			lastLoginAt: (r.last_login_at as number | null) ?? null,
		};
	}

	find(username: string): UserRecord | null {
		const r = this.db.prepare('SELECT * FROM users WHERE username = ?').get(username) as Record<string, unknown> | undefined;
		return r ? this.rowToUser(r) : null;
	}

	findById(id: number): UserRecord | null {
		const r = this.db.prepare('SELECT * FROM users WHERE id = ?').get(id) as Record<string, unknown> | undefined;
		return r ? this.rowToUser(r) : null;
	}

	count(): number {
		return (this.db.prepare('SELECT COUNT(*) AS c FROM users').get() as { c: number }).c;
	}

	create(username: string, passwordHash: string, role: RoleId, customPermissions: Permission[] | null = null): UserRecord {
		const createdAt = Date.now();
		const res = this.db
			.prepare(
				'INSERT INTO users (username, password_hash, role, custom_permissions, enabled, created_at) VALUES (?, ?, ?, ?, 1, ?)',
			)
			.run(username, passwordHash, role, customPermissions ? JSON.stringify(customPermissions) : null, createdAt);
		return {
			id: Number(res.lastInsertRowid),
			username,
			passwordHash,
			role,
			customPermissions,
			enabled: true,
			createdAt,
			lastLoginAt: null,
		};
	}

	update(
		id: number,
		patch: { passwordHash?: string; role?: RoleId; customPermissions?: Permission[] | null; enabled?: boolean },
	): void {
		const user = this.findById(id);
		if (!user) throw new Error('User not found');
		if (patch.passwordHash !== undefined)
			this.db.prepare('UPDATE users SET password_hash = ? WHERE id = ?').run(patch.passwordHash, id);
		if (patch.role !== undefined) this.db.prepare('UPDATE users SET role = ? WHERE id = ?').run(patch.role, id);
		if (patch.customPermissions !== undefined)
			this.db
				.prepare('UPDATE users SET custom_permissions = ? WHERE id = ?')
				.run(patch.customPermissions ? JSON.stringify(patch.customPermissions) : null, id);
		if (patch.enabled !== undefined) this.db.prepare('UPDATE users SET enabled = ? WHERE id = ?').run(patch.enabled ? 1 : 0, id);
	}

	delete(id: number): void {
		this.db.prepare('DELETE FROM users WHERE id = ?').run(id);
	}

	touchLogin(id: number): void {
		this.db.prepare('UPDATE users SET last_login_at = ? WHERE id = ?').run(Date.now(), id);
	}

	// ---- web sessions -------------------------------------------------

	createSession(token: string, userId: number, ttlMs: number, ip?: string): void {
		this.db
			.prepare('INSERT INTO web_sessions (token_hash, user_id, created_at, expires_at, ip) VALUES (?, ?, ?, ?, ?)')
			.run(hashToken(token), userId, Date.now(), Date.now() + ttlMs, ip ?? null);
	}

	/** Returns the user id when the token is valid, or null. */
	getSessionUser(token: string, now = Date.now()): number | null {
		const row = this.db
			.prepare('SELECT user_id, expires_at FROM web_sessions WHERE token_hash = ?')
			.get(hashToken(token)) as { user_id: number; expires_at: number } | undefined;
		if (!row) return null;
		if (row.expires_at <= now) {
			this.deleteSession(token);
			return null;
		}
		this.db.prepare('UPDATE web_sessions SET last_used_at = ? WHERE token_hash = ?').run(now, hashToken(token));
		return row.user_id;
	}

	deleteSession(token: string): void {
		this.db.prepare('DELETE FROM web_sessions WHERE token_hash = ?').run(hashToken(token));
	}

	deleteExpiredSessions(now = Date.now()): void {
		this.db.prepare('DELETE FROM web_sessions WHERE expires_at <= ?').run(now);
	}

	listSessions(): { userId: number; createdAt: number; expiresAt: number; ip: string | null }[] {
		const rows = this.db
			.prepare('SELECT user_id, created_at, expires_at, ip FROM web_sessions ORDER BY created_at DESC LIMIT 200')
			.all() as Record<string, unknown>[];
		return rows.map((r) => ({
			userId: r.user_id as number,
			createdAt: r.created_at as number,
			expiresAt: r.expires_at as number,
			ip: (r.ip as string | null) ?? null,
		}));
	}

	// ---- TeamSpeak identity mappings ------------------------------------

	getTs3Map(uid: string): Ts3UidMapRecord | null {
		const r = this.db.prepare('SELECT * FROM ts3_uid_map WHERE uid = ?').get(uid) as Record<string, unknown> | undefined;
		if (!r) return null;
		return {
			uid: r.uid as string,
			role: (r.role as RoleId | null) ?? null,
			displayName: (r.display_name as string | null) ?? null,
			customPermissions: r.custom_permissions ? (JSON.parse(r.custom_permissions as string) as Permission[]) : null,
		};
	}

	setTs3Map(uid: string, patch: { role?: RoleId | null; displayName?: string | null; customPermissions?: Permission[] | null }): void {
		const existing = this.getTs3Map(uid);
		const role = patch.role !== undefined ? patch.role : existing?.role ?? null;
		const displayName = patch.displayName !== undefined ? patch.displayName : existing?.displayName ?? null;
		const custom =
			patch.customPermissions !== undefined ? patch.customPermissions : existing?.customPermissions ?? null;
		this.db
			.prepare(
				`INSERT INTO ts3_uid_map (uid, role, display_name, custom_permissions, updated_at) VALUES (?, ?, ?, ?, ?)
				 ON CONFLICT(uid) DO UPDATE SET role = excluded.role, display_name = excluded.display_name,
				 custom_permissions = excluded.custom_permissions, updated_at = excluded.updated_at`,
			)
			.run(uid, role, displayName, custom ? JSON.stringify(custom) : null, Date.now());
	}

	deleteTs3Map(uid: string): void {
		this.db.prepare('DELETE FROM ts3_uid_map WHERE uid = ?').run(uid);
	}

	listTs3Maps(): Ts3UidMapRecord[] {
		const rows = this.db.prepare('SELECT * FROM ts3_uid_map ORDER BY uid').all() as Record<string, unknown>[];
		return rows.map((r) => ({
			uid: r.uid as string,
			role: (r.role as RoleId | null) ?? null,
			displayName: (r.display_name as string | null) ?? null,
			customPermissions: r.custom_permissions ? (JSON.parse(r.custom_permissions as string) as Permission[]) : null,
		}));
	}

	getGroupMaps(): { groupId: number; role: RoleId }[] {
		const rows = this.db
			.prepare('SELECT group_id, role FROM server_group_map ORDER BY group_id')
			.all() as Record<string, unknown>[];
		return rows.map((r) => ({ groupId: r.group_id as number, role: r.role as RoleId }));
	}

	setGroupMap(groupId: number, role: RoleId | null): void {
		if (role === null) {
			this.db.prepare('DELETE FROM server_group_map WHERE group_id = ?').run(groupId);
			return;
		}
		this.db
			.prepare(
				'INSERT INTO server_group_map (group_id, role, updated_at) VALUES (?, ?, ?) ON CONFLICT(group_id) DO UPDATE SET role = excluded.role, updated_at = excluded.updated_at',
			)
			.run(groupId, role, Date.now());
	}

	// ---- custom roles ----------------------------------------------------

	customRoles(): { id: string; name: string; permissions: Permission[] }[] {
		const rows = this.db.prepare('SELECT id, name, permissions FROM custom_roles').all() as Record<string, unknown>[];
		return rows.map((r) => ({
			id: r.id as string,
			name: r.name as string,
			permissions: JSON.parse(r.permissions as string) as Permission[],
		}));
	}

	saveCustomRole(id: string, name: string, permissions: Permission[]): void {
		if (permissions.some((p) => !ALL_PERMISSIONS.includes(p))) throw new Error('Unknown permission');
		this.db
			.prepare(
				'INSERT INTO custom_roles (id, name, permissions) VALUES (?, ?, ?) ON CONFLICT(id) DO UPDATE SET name = excluded.name, permissions = excluded.permissions',
			)
			.run(id, name, JSON.stringify(permissions));
	}

	deleteCustomRole(id: string): void {
		this.db.prepare('DELETE FROM custom_roles WHERE id = ?').run(id);
	}

	/** Resolve the effective permission set for a role id (preset or custom). */
	rolePermissions(role: RoleId): Permission[] {
		if (role in ROLE_PRESETS) return ROLE_PRESETS[role as keyof typeof ROLE_PRESETS];
		return this.customRoles().find((r) => r.id === role)?.permissions ?? [];
	}
}
