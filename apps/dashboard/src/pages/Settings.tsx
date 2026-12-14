import { useCallback, useEffect, useState } from 'react';
import type { Settings, SettingsSectionDef } from '@cadence/shared';
import { useStore } from '../store.tsx';
import { api, put } from '../api.ts';
import { Card, Toggle } from '../ui.tsx';

interface SettingsResponse {
	schema: SettingsSectionDef[];
	values: Settings;
	envPinned: string[];
	canEdit: boolean;
}

const SECTION_TITLES: Record<string, string> = {
	general: 'General',
	teamspeak: 'TeamSpeak Connection',
	identity: 'Bot Identity',
	channel: 'Channel',
	proxy: 'Proxy',
	providers: 'Music Providers',
	audio: 'Audio',
	queue: 'Queue',
	radio: 'Radio & Auto-DJ',
	permissions: 'Permissions',
	chatcommands: 'Chat Commands',
	automation: 'Automatic Behaviors',
	advanced: 'Advanced',
};

const IDENTITY_HELP =
	'The identity is the bot\'s TeamSpeak fingerprint. It is generated on first connect and stored in the data directory — it survives restarts, keeping the same unique client id. Export it to migrate the bot; never share it.';

export function Settings() {
	const { setToast, me } = useStore();
	const [data, setData] = useState<SettingsResponse | null>(null);
	const [section, setSection] = useState<string>('general');
	const [draft, setDraft] = useState<Record<string, Record<string, unknown>>>({});
	const [saving, setSaving] = useState(false);
	const [showReconnectConfirm, setShowReconnectConfirm] = useState(false);

	const load = useCallback(async () => {
		try {
			const res = await api<SettingsResponse>('/api/settings');
			setData(res);
			setDraft({});
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed to load settings');
		}
	}, [setToast]);

	useEffect(() => {
		void load();
	}, [load]);

	if (!data) return null;
	const canEdit = data.canEdit && me.permissions.includes('settings.edit');
	const active = data.schema.find((s) => s.id === section);
	const values = { ...data.values[section as keyof Settings], ...draft[section] } as Record<string, unknown>;
	const pinned = new Set(data.envPinned);
	const dirty = Object.keys(draft[section] ?? {}).length > 0;

	const setField = (key: string, value: unknown) => {
		setDraft((d) => ({ ...d, [section]: { ...(d[section] ?? {}), [key]: value } }));
	};

	const save = async (confirmReconnect: boolean) => {
		if (!draft[section]) return;
		setSaving(true);
		setShowReconnectConfirm(false);
		try {
			const res = await put<{ ok: boolean; applied: string[]; requiresReconnect: boolean }>(
				`/api/settings/${section}`,
				{ values: draft[section], confirmReconnect },
			);
			setToast(`Saved: ${res.applied.join(', ') || 'no changes'}`);
			await load();
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Save failed');
		} finally {
			setSaving(false);
		}
	};

	const trySave = async () => {
		if (!active) return;
		const needsReconnect = active.fields.some((f) => f.requiresReconnect && draft[section]?.[f.key] !== undefined);
		if (needsReconnect) {
			setShowReconnectConfirm(true);
			return;
		}
		await save(false);
	};

	return (
		<>
			<div className="page-header">
				<div>
					<h1 className="page-title">Settings</h1>
					<p className="page-subtitle">Every change is validated, persisted and — where possible — applied live.</p>
				</div>
				{canEdit && dirty ? (
					<div className="row">
						<button type="button" className="btn" onClick={() => setDraft((d) => ({ ...d, [section]: {} }))}>
							Discard
						</button>
						<button type="button" className="btn primary" disabled={saving} onClick={() => void trySave()}>
							{saving ? 'Saving…' : 'Save changes'}
						</button>
					</div>
				) : null}
			</div>

			<div className="row" style={{ flexWrap: 'wrap', gap: 6, marginBottom: 18 }}>
				{data.schema.map((s) => (
					<button
						key={s.id}
						type="button"
						className={`badge ${s.id === section ? 'accent' : ''}`}
						style={{ cursor: 'pointer', padding: '6px 14px' }}
						onClick={() => setSection(s.id)}
					>
						{SECTION_TITLES[s.id] ?? s.id}
					</button>
				))}
			</div>

			{showReconnectConfirm ? (
				<Card style={{ marginBottom: 16, borderColor: 'var(--warn)' }}>
					<p style={{ margin: '0 0 10px' }}>
						Some of these settings only apply when the TeamSpeak connection is re-established. Reconnect now? The bot will rejoin the configured channel.
					</p>
					<div className="row">
						<button type="button" className="btn primary" onClick={() => void save(true)}>
							Save &amp; reconnect
						</button>
						<button type="button" className="btn" onClick={() => void save(false)}>
							Save without reconnecting
						</button>
						<button type="button" className="btn ghost" onClick={() => setShowReconnectConfirm(false)}>
							Cancel
						</button>
					</div>
				</Card>
			) : null}

			{active ? (
				<Card title={SECTION_TITLES[active.id] ?? active.id}>
					<p className="muted" style={{ marginTop: 0 }}>{active.description}</p>
					{active.fields.map((field) => {
						const value = values[field.key];
						const isPinned = pinned.has(`${active.id}.${field.key}`);
						const disabled = !canEdit || isPinned || Boolean(field.readonly);
						return (
							<div className="field" key={field.key} style={{ maxWidth: 560 }}>
								<label htmlFor={`set-${field.key}`}>
									{field.label}
									{isPinned ? <span className="faint" style={{ fontWeight: 400 }}> — pinned by environment variable</span> : null}
								</label>
								{field.type === 'boolean' ? (
									<Toggle on={Boolean(value)} onChange={(v) => !disabled && setField(field.key, v)} />
								) : field.type === 'enum' ? (
									<select
										id={`set-${field.key}`}
										value={String(value ?? '')}
										disabled={disabled}
										onChange={(e) => setField(field.key, e.target.value)}
									>
										{(field.options ?? []).map((opt) => (
											<option key={opt} value={opt}>{opt}</option>
										))}
									</select>
								) : field.type === 'number' ? (
									<input
										id={`set-${field.key}`}
										type="number"
										value={Number(value ?? 0)}
										min={field.min}
										max={field.max}
										step={field.step ?? 1}
										disabled={disabled}
										onChange={(e) => setField(field.key, Number(e.target.value))}
									/>
								) : field.key === 'identity' ? (
									<IdentityEditor identity={String(value ?? '')} canEdit={canEdit} onSaved={load} />
								) : field.type === 'json' ? (
									<JsonField
										key={`${active.id}.${field.key}`}
										id={`set-${field.key}`}
										value={value}
										disabled={disabled}
										onChange={(v) => setField(field.key, v)}
									/>
								) : field.type === 'text' ? (
									<textarea
										id={`set-${field.key}`}
										rows={2}
										value={String(value ?? '')}
										disabled={disabled}
										onChange={(e) => setField(field.key, e.target.value)}
									/>
								) : field.type === 'secret' ? (
									<input
										id={`set-${field.key}`}
										type="password"
										value={String(value ?? '')}
										disabled={disabled}
										placeholder="unchanged"
										onChange={(e) => setField(field.key, e.target.value)}
									/>
								) : (
									<input
										id={`set-${field.key}`}
										type={field.type === 'url' ? 'url' : 'text'}
										value={String(value ?? '')}
										disabled={disabled}
										onChange={(e) => setField(field.key, e.target.value)}
									/>
								)}
								{field.help ? <span className="help">{field.help}</span> : null}
							</div>
						);
					})}
					{active.id === 'identity' ? <p className="help">{IDENTITY_HELP}</p> : null}
				</Card>
			) : null}
		</>
	);
}

function JsonField({ id, value, disabled, onChange }: { id: string; value: unknown; disabled: boolean; onChange: (value: unknown) => void }) {
	const [text, setText] = useState(() => JSON.stringify(value ?? null, null, 2));
	const [error, setError] = useState<string | null>(null);
	return (
		<>
			<textarea
				id={id}
				rows={4}
				value={text}
				disabled={disabled}
				spellCheck={false}
				style={{ fontFamily: 'monospace' }}
				onChange={(e) => {
					const next = e.target.value;
					setText(next);
					try {
						onChange(JSON.parse(next));
						setError(null);
					} catch (err) {
						setError(err instanceof Error ? err.message : 'Invalid JSON');
					}
				}}
			/>
			{error ? <span className="help" style={{ color: 'var(--error)' }}>Invalid JSON — {error}</span> : null}
		</>
	);
}

function IdentityEditor({ identity, canEdit, onSaved }: { identity: string; canEdit: boolean; onSaved: () => Promise<void> }) {
	const { setToast } = useStore();
	const [imported, setImported] = useState('');
	return (
		<div>
			<div className="row" style={{ flexWrap: 'wrap' }}>
				<span className="mono faint" style={{ fontSize: 12, wordBreak: 'break-all' }}>
					{identity ? `${identity.slice(0, 24)}…${identity.slice(-12)}` : 'no identity yet (created on first connect)'}
				</span>
				<button
					type="button"
					className="btn small"
					onClick={() => {
						void navigator.clipboard?.writeText(identity);
						setToast('Identity copied');
					}}
					disabled={!identity}
				>
					Export (copy)
				</button>
			</div>
			{canEdit ? (
				<div className="row" style={{ marginTop: 8, flexWrap: 'wrap' }}>
					<input
						style={{ flex: '1 1 260px' }}
						placeholder="Paste an identity string to import…"
						value={imported}
						onChange={(e) => setImported(e.target.value)}
					/>
					<button
						type="button"
						className="btn small"
						disabled={!imported.trim()}
						onClick={() => void put('/api/settings/identity', { identity: imported.trim() })
							.then(() => {
								setImported('');
								setToast('Identity saved — reconnect to use it');
								return onSaved();
							})
							.catch((e: Error) => setToast(e.message))}
					>
						Import identity
					</button>
				</div>
			) : null}
		</div>
	);
}
