import { useCallback, useEffect, useState } from 'react';
import type { Permission } from '@cadence/shared';
import { ALL_PERMISSIONS, PERMISSION_LABELS, ROLE_PRESETS } from '@cadence/shared';
import { useStore } from '../store.tsx';
import { api, del, patch, post, put } from '../api.ts';
import { Badge, Card, Icon } from '../ui.tsx';

interface UserRow {
	id: number;
	username: string;
	role: string;
	customPermissions: string[] | null;
	enabled: boolean;
	lastLoginAt: number | null;
}
interface UidMap {
	uid: string;
	role: string | null;
	displayName: string | null;
	customPermissions: string[] | null;
}
interface CustomRole {
	id: string;
	name: string;
	permissions: string[];
}

export function Users() {
	const { setToast, me, hasPermission } = useStore();
	const [users, setUsers] = useState<UserRow[]>([]);
	const [uidMaps, setUidMaps] = useState<UidMap[]>([]);
	const [groupMaps, setGroupMaps] = useState<{ groupId: number; role: string }[]>([]);
	const [customRoles, setCustomRoles] = useState<CustomRole[]>([]);
	const [tab, setTab] = useState<'users' | 'ts3' | 'roles'>('users');
	const canManage = hasPermission('users.manage');

	const load = useCallback(async () => {
		if (!canManage) return;
		try {
			const [u, m] = await Promise.all([
				api<{ users: UserRow[] }>('/api/users'),
				api<{ uidMaps: UidMap[]; groupMaps: { groupId: number; role: string }[] }>('/api/ts3-mappings'),
			]);
			setUsers(u.users);
			setUidMaps(m.uidMaps);
			setGroupMaps(m.groupMaps);
			setCustomRoles([]);
			const perms = await api<{ customRoles: CustomRole[] }>('/api/permissions');
			setCustomRoles(perms.customRoles);
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed');
		}
	}, [canManage, setToast]);

	useEffect(() => {
		void load();
	}, [load]);

	if (!canManage) {
		return (
			<>
				<h1 className="page-title">Users &amp; Roles</h1>
				<Card>You don't have permission to manage users.</Card>
			</>
		);
	}

	const roleOptions = ['admin', 'moderator', 'dj', 'listener', ...customRoles.map((r) => r.id)];

	const changeRole = async (user: UserRow, role: string) => {
		await patch(`/api/users/${user.id}`, { role });
		await load();
	};

	return (
		<>
			<div className="page-header">
				<div>
					<h1 className="page-title">Users &amp; Roles</h1>
					<p className="page-subtitle">Dashboard accounts, TeamSpeak user mappings and role definitions.</p>
				</div>
			</div>

			<div className="row" style={{ gap: 6, marginBottom: 18 }}>
				<button type="button" className={`badge ${tab === 'users' ? 'accent' : ''}`} style={{ cursor: 'pointer', padding: '6px 14px' }} onClick={() => setTab('users')}>
					Dashboard users
				</button>
				<button type="button" className={`badge ${tab === 'ts3' ? 'accent' : ''}`} style={{ cursor: 'pointer', padding: '6px 14px' }} onClick={() => setTab('ts3')}>
					TeamSpeak mappings
				</button>
				<button type="button" className={`badge ${tab === 'roles' ? 'accent' : ''}`} style={{ cursor: 'pointer', padding: '6px 14px' }} onClick={() => setTab('roles')}>
					Roles &amp; permissions
				</button>
			</div>

			{tab === 'users' ? (
				<UsersTab
					users={users}
					roleOptions={roleOptions}
					currentUsername={me.user?.username}
					onChangeRole={changeRole}
					reload={load}
					setToast={setToast}
				/>
			) : null}
			{tab === 'ts3' ? (
				<Ts3MapsTab
					uidMaps={uidMaps}
					groupMaps={groupMaps}
					roleOptions={roleOptions}
					channels={[]}
					reload={load}
					setToast={setToast}
				/>
			) : null}
			{tab === 'roles' ? <RolesTab customRoles={customRoles} reload={load} setToast={setToast} /> : null}
		</>
	);
}

function UsersTab({
	users,
	roleOptions,
	currentUsername,
	onChangeRole,
	reload,
	setToast,
}: {
	users: UserRow[];
	roleOptions: string[];
	currentUsername?: string;
	onChangeRole: (user: UserRow, role: string) => Promise<void>;
	reload: () => Promise<void>;
	setToast: (s: string) => void;
}) {
	const [username, setUsername] = useState('');
	const [password, setPassword] = useState('');
	const [role, setRole] = useState('dj');
	const [pwFor, setPwFor] = useState<UserRow | null>(null);
	const [newPw, setNewPw] = useState('');

	const create = async () => {
		try {
			await post('/api/users', { username, password, role });
			setUsername('');
			setPassword('');
			await reload();
			setToast(`User "${username}" created`);
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed');
		}
	};

	return (
		<div className="grid cols-2">
			<Card title="Create dashboard user">
				<div className="field">
					<label>Username</label>
					<input value={username} onChange={(e) => setUsername(e.target.value)} />
				</div>
				<div className="field">
					<label>Password</label>
					<input type="password" value={password} onChange={(e) => setPassword(e.target.value)} />
				</div>
				<div className="field">
					<label>Role</label>
					<select value={role} onChange={(e) => setRole(e.target.value)}>
						{roleOptions.map((r) => (
							<option key={r}>{r}</option>
						))}
					</select>
				</div>
				<button type="button" className="btn primary" disabled={!username || password.length < 8} onClick={() => void create()}>
					<Icon name="plus" size={14} /> Create user
				</button>
			</Card>
			<Card title={`Users (${users.length})`}>
				<table className="table">
					<thead>
						<tr>
							<th>User</th>
							<th>Role</th>
							<th>Status</th>
							<th />
						</tr>
					</thead>
					<tbody>
						{users.map((user) => (
							<tr key={user.id}>
								<td>{user.username}{user.username === currentUsername ? <span className="faint"> (you)</span> : null}</td>
								<td>
									<select value={user.role} onChange={(e) => void onChangeRole(user, e.target.value)}>
										{roleOptions.map((r) => (
											<option key={r}>{r}</option>
										))}
									</select>
								</td>
								<td>{user.enabled ? <Badge kind="good">enabled</Badge> : <Badge kind="error">disabled</Badge>}</td>
								<td className="row">
									<button type="button" className="btn small" onClick={() => setPwFor(user)}>
										Password
									</button>
									<button
										type="button"
										className="btn small"
										onClick={() => void patch(`/api/users/${user.id}`, { enabled: !user.enabled }).then(reload)}
									>
										{user.enabled ? 'Disable' : 'Enable'}
									</button>
									{user.username !== currentUsername ? (
										<button
											type="button"
											className="icon-btn"
											title="Delete"
											onClick={() => void del(`/api/users/${user.id}`).then(reload).catch((e: Error) => setToast(e.message))}
										>
											<Icon name="trash" size={13} />
										</button>
									) : null}
								</td>
							</tr>
						))}
					</tbody>
				</table>
			</Card>
			{pwFor ? (
				<Card title={`New password for ${pwFor.username}`} style={{ gridColumn: '1 / -1' }}>
					<div className="row" style={{ flexWrap: 'wrap' }}>
						<input
							type="password"
							style={{ flex: '1 1 240px' }}
							placeholder="New password (min 8 chars)"
							value={newPw}
							onChange={(e) => setNewPw(e.target.value)}
						/>
						<button
							type="button"
							className="btn primary"
							disabled={newPw.length < 8}
							onClick={() => void patch(`/api/users/${pwFor.id}`, { password: newPw }).then(async () => {
								setPwFor(null);
								setNewPw('');
								setToast('Password updated');
								await reload();
							})}
						>
							Update
						</button>
						<button type="button" className="btn" onClick={() => setPwFor(null)}>
							Cancel
						</button>
					</div>
				</Card>
			) : null}
		</div>
	);
}

function Ts3MapsTab({
	uidMaps,
	groupMaps,
	roleOptions,
	reload,
	setToast,
}: {
	uidMaps: UidMap[];
	groupMaps: { groupId: number; role: string }[];
	roleOptions: string[];
	channels: { id: number; name: string }[];
	reload: () => Promise<void>;
	setToast: (s: string) => void;
}) {
	const [uid, setUid] = useState('');
	const [uidRole, setUidRole] = useState('dj');
	const [groupId, setGroupId] = useState('');
	const [groupRole, setGroupRole] = useState('dj');

	const addUid = async () => {
		if (!uid.trim()) return;
		try {
			await put('/api/ts3-mappings/uid', { uid: uid.trim(), role: uidRole });
			setUid('');
			await reload();
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed');
		}
	};

	const addGroup = async () => {
		const id = Number(groupId);
		if (!Number.isInteger(id)) {
			setToast('Server group id must be a number');
			return;
		}
		await put('/api/ts3-mappings/group', { groupId: id, role: groupRole });
		setGroupId('');
		await reload();
	};

	return (
		<div className="grid cols-2">
			<Card title="TeamSpeak user → role (per-unique-id override)">
				<div className="row" style={{ flexWrap: 'wrap' }}>
					<input style={{ flex: '1 1 220px' }} placeholder="TS3 unique id (uid)" value={uid} onChange={(e) => setUid(e.target.value)} />
					<select value={uidRole} onChange={(e) => setUidRole(e.target.value)} style={{ width: 'auto' }}>
						{roleOptions.map((r) => (
							<option key={r}>{r}</option>
						))}
					</select>
					<button type="button" className="btn primary" onClick={() => void addUid()}>
						Map
					</button>
				</div>
				{uidMaps.length === 0 ? (
					<p className="faint" style={{ marginTop: 10 }}>No per-user overrides. Unknown users get the default listener role.</p>
				) : (
					<table className="table" style={{ marginTop: 10 }}>
						<tbody>
							{uidMaps.map((m) => (
								<tr key={m.uid}>
									<td className="mono" style={{ fontSize: 11 }}>{m.uid}</td>
									<td>
										<Badge kind="accent">{m.role ?? 'none'}</Badge>
									</td>
									<td>
										<button
											type="button"
											className="icon-btn"
											title="Remove"
											onClick={() => void del(`/api/ts3-mappings/uid/${encodeURIComponent(m.uid)}`).then(reload)}
										>
											<Icon name="trash" size={13} />
										</button>
									</td>
								</tr>
							))}
						</tbody>
					</table>
				)}
			</Card>
			<Card title="TeamSpeak server group → role">
				<p className="help">When a user with one of these server groups joins, they get the most powerful mapped role.</p>
				<div className="row" style={{ flexWrap: 'wrap' }}>
					<input style={{ width: 120 }} placeholder="Group id" value={groupId} onChange={(e) => setGroupId(e.target.value)} />
					<select value={groupRole} onChange={(e) => setGroupRole(e.target.value)} style={{ width: 'auto' }}>
						{roleOptions.map((r) => (
							<option key={r}>{r}</option>
						))}
					</select>
					<button type="button" className="btn primary" onClick={() => void addGroup()}>
						Map
					</button>
				</div>
				{groupMaps.length === 0 ? (
					<p className="faint" style={{ marginTop: 10 }}>No group mappings yet.</p>
				) : (
					<table className="table" style={{ marginTop: 10 }}>
						<tbody>
							{groupMaps.map((m) => (
								<tr key={m.groupId}>
									<td className="mono">{m.groupId}</td>
									<td>
										<Badge kind="accent">{m.role}</Badge>
									</td>
									<td>
										<button type="button" className="icon-btn" title="Remove" onClick={() => void put('/api/ts3-mappings/group', { groupId: m.groupId, role: null }).then(reload)}>
											<Icon name="trash" size={13} />
										</button>
									</td>
								</tr>
							))}
						</tbody>
					</table>
				)}
			</Card>
		</div>
	);
}

function RolesTab({ customRoles, reload, setToast }: { customRoles: CustomRole[]; reload: () => Promise<void>; setToast: (s: string) => void }) {
	const [name, setName] = useState('');
	const [id, setId] = useState('');
	const [selected, setSelected] = useState<Set<Permission>>(new Set());

	const create = async () => {
		try {
			await post('/api/roles', { id: id.trim(), name: name.trim(), permissions: [...selected] });
			setName('');
			setId('');
			setSelected(new Set());
			await reload();
			setToast('Role created');
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed');
		}
	};

	return (
		<div className="grid cols-2">
			<Card title="Built-in roles">
				<table className="table">
					<tbody>
						{(Object.keys(ROLE_PRESETS) as (keyof typeof ROLE_PRESETS)[]).map((role) => (
							<tr key={role}>
								<td style={{ fontWeight: 600 }}>{role}</td>
								<td className="muted" style={{ fontSize: 13 }}>{ROLE_PRESETS[role].length} permissions</td>
							</tr>
						))}
					</tbody>
				</table>
				<p className="help">Roles are ordered admin → moderator → dj → listener; users get the most powerful role they hold.</p>
			</Card>
			<Card title="Create custom role">
				<div className="field">
					<label>Name</label>
					<input value={name} onChange={(e) => setName(e.target.value)} placeholder="Guest DJ" />
				</div>
				<div className="field">
					<label>Id</label>
					<input value={id} onChange={(e) => setId(e.target.value)} placeholder="guest-dj" />
				</div>
				<div className="field">
					<label>Permissions</label>
					<div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fill, minmax(230px, 1fr))', gap: 4 }}>
						{ALL_PERMISSIONS.map((perm) => (
							<label key={perm} className="row" style={{ gap: 6, fontSize: 12, color: 'var(--text-dim)', cursor: 'pointer' }}>
								<input
									type="checkbox"
									checked={selected.has(perm)}
									onChange={(e) => {
										const next = new Set(selected);
										if (e.target.checked) next.add(perm);
										else next.delete(perm);
										setSelected(next);
									}}
								/>
								{perm}
							</label>
						))}
					</div>
				</div>
				<button type="button" className="btn primary" disabled={!name.trim() || !id.trim()} onClick={() => void create()}>
					Create role
				</button>
				{customRoles.length > 0 ? (
					<table className="table" style={{ marginTop: 14 }}>
						<tbody>
							{customRoles.map((role) => (
								<tr key={role.id}>
									<td style={{ fontWeight: 600 }}>{role.name}</td>
									<td className="faint mono" style={{ fontSize: 11 }}>{role.id}</td>
									<td className="muted" style={{ fontSize: 13 }}>{role.permissions.length} permissions</td>
									<td>
										<button type="button" className="icon-btn" title="Delete" onClick={() => void del(`/api/roles/${role.id}`).then(reload)}>
											<Icon name="trash" size={13} />
										</button>
									</td>
								</tr>
							))}
						</tbody>
					</table>
				) : null}
			</Card>
		</div>
	);
}
