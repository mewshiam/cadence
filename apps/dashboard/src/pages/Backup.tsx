import { useRef, useState } from 'react';
import { useStore } from '../store.tsx';
import { api, post } from '../api.ts';
import { Card, Icon } from '../ui.tsx';

export function Backup() {
	const { setToast, hasPermission } = useStore();
	const [restoring, setRestoring] = useState(false);
	const fileRef = useRef<HTMLInputElement>(null);
	const [result, setResult] = useState<{ ok: boolean; errors: string[]; restored: { playlists: number; stations: number } } | null>(null);

	if (!hasPermission('backup.manage')) {
		return (
			<>
				<h1 className="page-title">Backup &amp; Restore</h1>
				<Card>You don't have permission to manage backups.</Card>
			</>
		);
	}

	const restore = async (file: File) => {
		setRestoring(true);
		setResult(null);
		try {
			const text = await file.text();
			const bundle = JSON.parse(text) as { cadence?: boolean };
			if (!bundle.cadence) {
				setToast('Not a Cadence backup file');
				return;
			}
			const res = await post<{ ok: boolean; errors: string[]; restored: { playlists: number; stations: number } }>('/api/backup/restore', JSON.parse(text));
			setResult(res);
			setToast(res.ok ? 'Backup restored' : `Restored with ${res.errors.length} warnings`);
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Restore failed');
		} finally {
			setRestoring(false);
			if (fileRef.current) fileRef.current.value = '';
		}
	};

	return (
		<>
			<div className="page-header">
				<div>
					<h1 className="page-title">Backup &amp; Restore</h1>
					<p className="page-subtitle">Export everything as a portable JSON bundle, or restore one.</p>
				</div>
			</div>

			<div className="grid cols-2">
				<Card title="Export">
					<p className="muted" style={{ marginTop: 0 }}>
						The bundle contains settings, users (without passwords), TeamSpeak mappings, the bot identity,
						playlists, radio stations and recent history.
					</p>
					<a className="btn primary" href="/api/backup/export" download>
						<Icon name="download" size={15} /> Download backup
					</a>
					<p className="help" style={{ marginTop: 10 }}>
						For a byte-exact backup, also stop the container and copy the <code className="inline">data/</code> volume —
						see <code className="inline">docs/BACKUP.md</code>.
					</p>
				</Card>

				<Card title="Restore">
					<p className="muted" style={{ marginTop: 0 }}>
						Restoring appends playlists and stations, and replaces settings, roles and mappings.
						Accounts are restored without passwords — set new ones afterwards.
					</p>
					<label className="btn" style={{ cursor: 'pointer' }}>
						<Icon name="upload" size={15} /> {restoring ? 'Restoring…' : 'Choose backup file'}
						<input
							ref={fileRef}
							type="file"
							accept=".json"
							style={{ display: 'none' }}
							onChange={(e) => {
								const file = e.target.files?.[0];
								if (file) void restore(file);
							}}
						/>
					</label>
					{result ? (
						<div style={{ marginTop: 12 }}>
							<p className="muted" style={{ margin: '4px 0' }}>
								Restored {result.restored.playlists} playlists and {result.restored.stations} stations.
							</p>
							{result.errors.length > 0 ? (
								<div className="log-view" style={{ maxHeight: 180 }}>
									{result.errors.map((err, i) => (
										<div key={i}>⚠ {err}</div>
									))}
								</div>
							) : null}
						</div>
					) : null}
				</Card>
			</div>
		</>
	);
}
