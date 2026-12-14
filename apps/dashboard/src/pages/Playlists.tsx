import { useCallback, useEffect, useState } from 'react';
import type { PlaylistRecord, PlaylistItemRecord } from '@cadence/core';
import { useStore } from '../store.tsx';
import { api, del, formatDuration, post } from '../api.ts';
import { Artwork, Card, Empty, Icon } from '../ui.tsx';

interface PlaylistList extends PlaylistRecord {
	items: number;
}

export function Playlists() {
	const { setToast, refresh: refreshStore } = useStore();
	const [lists, setLists] = useState<PlaylistList[]>([]);
	const [open, setOpen] = useState<PlaylistRecord | null>(null);
	const [items, setItems] = useState<PlaylistItemRecord[]>([]);
	const [name, setName] = useState('');
	const [urls, setUrls] = useState('');
	const [busy, setBusy] = useState(false);

	const load = useCallback(async () => {
		try {
			setLists(await api<PlaylistList[]>('/api/playlists'));
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed to load playlists');
		}
	}, [setToast]);

	useEffect(() => {
		void load();
	}, [load]);

	const openPlaylist = async (list: { id: number }) => {
		const res = await api<{ playlist: PlaylistRecord; items: PlaylistItemRecord[] }>(`/api/playlists/${list.id}`);
		setOpen(res.playlist);
		setItems(res.items);
	};

	const create = async () => {
		if (!name.trim()) return;
		setBusy(true);
		try {
			await post('/api/playlists', { name: name.trim(), trackUrls: urls.split(/\r?\n/).map((l) => l.trim()).filter(Boolean) });
			setName('');
			setUrls('');
			await load();
			setToast('Playlist created');
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed');
		} finally {
			setBusy(false);
		}
	};

	const playPlaylist = async (id: number, only: boolean, shuffle: boolean) => {
		try {
			const res = await post<{ added: number }>(`/api/playlists/${id}/play`, { only, shuffle });
			setToast(`Queued ${res.added} tracks${shuffle ? ' (shuffled)' : ''}`);
			await refreshStore();
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed');
		}
	};

	const removeItem = async (playlistId: number, itemId: number) => {
		try {
			await del(`/api/playlists/${playlistId}/items/${itemId}`);
			await openPlaylist({ ...(open as PlaylistRecord), id: playlistId } as PlaylistRecord);
			await load();
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed');
		}
	};

	const importFile = async (file: File) => {
		const text = await file.text();
		try {
			const parsed = JSON.parse(text) as { name?: string; items?: { url?: string }[]; raw?: string };
			const raw = parsed.items ? parsed.items.map((i) => i.url ?? '').filter(Boolean).join('\n') : (parsed.raw ?? '');
			const name = parsed.name ?? file.name.replace(/\.[a-z]+$/i, '');
			await post('/api/playlists/import', { name, raw });
			await load();
			setToast('Playlist imported');
		} catch {
			// Fall back to plain URL list.
			await post('/api/playlists/import', { name: file.name.replace(/\.[a-z]+$/i, ''), raw: text });
			await load();
			setToast('Playlist imported (URL list)');
		}
	};

	return (
		<>
			<div className="page-header">
				<div>
					<h1 className="page-title">Playlists</h1>
					<p className="page-subtitle">Save, load, import and export playlists.</p>
				</div>
				<label className="btn" style={{ cursor: 'pointer' }}>
					<Icon name="upload" size={15} /> Import
					<input
						type="file"
						accept=".json,.txt,.m3u,.pls"
						style={{ display: 'none' }}
						onChange={(e) => {
							const file = e.target.files?.[0];
							if (file) void importFile(file);
						}}
					/>
				</label>
			</div>

			<div className="grid cols-2">
				<Card title="Create playlist">
					<div className="field">
						<label htmlFor="pl-name">Name</label>
						<input id="pl-name" value={name} onChange={(e) => setName(e.target.value)} placeholder="My favorites" />
					</div>
					<div className="field">
						<label htmlFor="pl-urls">Track URLs (one per line — YouTube, SoundCloud, direct…)</label>
						<textarea id="pl-urls" rows={5} value={urls} onChange={(e) => setUrls(e.target.value)} placeholder={'https://youtube.com/watch?v=…\nhttps://soundcloud.com/…'} />
					</div>
					<button type="button" className="btn primary" disabled={busy || !name.trim()} onClick={() => void create()}>
						<Icon name="plus" size={15} /> Create
					</button>
				</Card>

				<Card title="Saved playlists">
					{lists.length === 0 ? (
						<Empty text="No playlists yet." icon="playlist" />
					) : (
						<div>
							{lists.map((list) => (
								<div className="track-row" key={list.id}>
									<div className="thumb placeholder" style={{ fontSize: 16 }}>🎶</div>
									<div className="grow">
										<div className="track-title">{list.name}</div>
										<div className="track-artist">{list.items} tracks</div>
									</div>
									<button type="button" className="btn small" onClick={() => void playPlaylist(list.id, false, false)}>Play</button>
									<button type="button" className="btn small" title="Shuffle then queue" onClick={() => void playPlaylist(list.id, false, true)}>🔀</button>
									<button type="button" className="icon-btn" title="Open" onClick={() => void openPlaylist(list)}>
										<Icon name="list" size={13} />
									</button>
									<a className="icon-btn" title="Export" href={`/api/playlists/${list.id}/export`} download>
										<Icon name="download" size={13} />
									</a>
									<button
										type="button"
										className="icon-btn"
										title="Delete"
										onClick={() => void del(`/api/playlists/${list.id}`).then(load).catch((e: Error) => setToast(e.message))}
									>
										<Icon name="trash" size={13} />
									</button>
								</div>
							))}
						</div>
					)}
				</Card>
			</div>

			{open ? (
				<Card title={`${open.name} — tracks`} style={{ marginTop: 16 }}>
					{items.length === 0 ? (
						<Empty text="This playlist is empty." />
					) : (
						<div>
							{items.map((item, i) => (
								<div className="track-row" key={item.id}>
									<span className="faint mono" style={{ width: 20 }}>{i + 1}</span>
									<Artwork url={item.track.thumbnailUrl} title={item.track.title} />
									<div className="grow">
										<div className="track-title">{item.track.title}</div>
										<div className="track-artist">{item.track.artist ?? item.track.provider}</div>
									</div>
									<span className="faint mono" style={{ fontSize: 12 }}>{formatDuration(item.track.durationSec)}</span>
									<button type="button" className="icon-btn" title="Remove" onClick={() => void removeItem(open.id, item.id)}>
										<Icon name="trash" size={13} />
									</button>
								</div>
							))}
						</div>
					)}
				</Card>
			) : null}
		</>
	);
}
