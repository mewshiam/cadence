import { useCallback, useEffect, useState } from 'react';
import type { RadioStation } from '@cadence/shared';
import { useStore } from '../store.tsx';
import { api, del, formatDuration, patch, post } from '../api.ts';
import { Card, Empty, Icon } from '../ui.tsx';

export function Radio() {
	const { snapshot, setToast, refresh } = useStore();
	const [stations, setStations] = useState<RadioStation[]>([]);
	const [name, setName] = useState('');
	const [url, setUrl] = useState('');
	const [genre, setGenre] = useState('');

	const load = useCallback(async () => {
		try {
			setStations(await api<RadioStation[]>('/api/radio/stations'));
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed to load stations');
		}
	}, [setToast]);

	useEffect(() => {
		void load();
	}, [load]);

	if (!snapshot) return null;
	const pb = snapshot.playback;
	const radioOn = pb.status === 'radio' && pb.radioStation;

	const addStation = async () => {
		if (!name.trim() || !/^https?:\/\//.test(url)) {
			setToast('Name and http(s) stream URL required');
			return;
		}
		try {
			await post('/api/radio/stations', { name: name.trim(), url, genre: genre.trim() || undefined });
			setName('');
			setUrl('');
			setGenre('');
			await load();
			setToast('Station added');
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed');
		}
	};

	const start = async (station: RadioStation) => {
		try {
			await post('/api/radio/start', { stationId: station.id });
			setToast(`📻 ${station.name}`);
			await refresh();
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed');
		}
	};

	const stopRadio = async () => {
		try {
			await post('/api/radio/stop');
			await refresh();
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed');
		}
	};

	const toggleEnabled = async (station: RadioStation) => {
		await patch(`/api/radio/stations/${station.id}`, { enabled: !station.enabled });
		await load();
	};

	const move = async (station: RadioStation, direction: -1 | 1) => {
		const ids = stations.map((s) => s.id);
		const idx = ids.indexOf(station.id);
		const target = idx + direction;
		if (idx === -1 || target < 0 || target >= ids.length) return;
		[ids[idx], ids[target]] = [ids[target]!, ids[idx]!];
		await post('/api/radio/stations/reorder', { orderedIds: ids });
		await load();
	};

	return (
		<>
			<div className="page-header">
				<div>
					<h1 className="page-title">Radio &amp; Auto-DJ</h1>
					<p className="page-subtitle">
						Stations play automatically when the queue is empty (Auto-DJ), in the configured fallback order.
					</p>
				</div>
				{radioOn ? (
					<button type="button" className="btn danger" onClick={() => void stopRadio()}>
						<Icon name="stop" size={14} /> Stop radio
					</button>
				) : null}
			</div>

			<Card title="Now on air" style={{ marginBottom: 16 }}>
				{radioOn ? (
					<div className="track-row" style={{ padding: 0 }}>
						<div className="thumb placeholder" style={{ fontSize: 18 }}>📻</div>
						<div className="grow">
							<div className="track-title">{pb.radioTitle || pb.radioStation!.name}</div>
							<div className="track-artist">Live · {pb.radioStation!.name}</div>
						</div>
						<span className="badge accent">LIVE</span>
					</div>
				) : (
					<Empty text="Radio is not playing. It starts automatically when the queue runs empty (Settings → Radio & Auto-DJ)." icon="radio" />
				)}
			</Card>

			<div className="grid cols-2">
				<Card title="Add station">
					<div className="field">
						<label htmlFor="radio-name">Name</label>
						<input id="radio-name" value={name} onChange={(e) => setName(e.target.value)} placeholder="SomaFM Groove Salad" />
					</div>
					<div className="field">
						<label htmlFor="radio-url">Stream URL</label>
						<input id="radio-url" value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://ice1.somafm.com/groovesalad-128-mp3" />
					</div>
					<div className="field">
						<label htmlFor="radio-genre">Genre (optional)</label>
						<input id="radio-genre" value={genre} onChange={(e) => setGenre(e.target.value)} />
					</div>
					<button type="button" className="btn primary" onClick={() => void addStation()}>
						<Icon name="plus" size={15} /> Add station
					</button>
					<p className="help">Also supports .m3u/.pls playlist URLs — they are expanded automatically.</p>
				</Card>

				<Card title="Stations (fallback order)">
					{stations.length === 0 ? (
						<Empty text="No stations configured." icon="radio" />
					) : (
						<div>
							{stations.map((station, i) => (
								<div className="track-row" key={station.id} style={{ opacity: station.enabled ? 1 : 0.5 }}>
									<div className="thumb placeholder" style={{ fontSize: 16 }}>📻</div>
									<div className="grow">
										<div className="track-title">{station.name}</div>
										<div className="track-artist">
											{station.genre ? `${station.genre} · ` : ''}
											{station.url.replace(/^https?:\/\//, '').slice(0, 42)}
										</div>
									</div>
									<button type="button" className="icon-btn" title="Move up" disabled={i === 0} onClick={() => void move(station, -1)}>↑</button>
									<button type="button" className="icon-btn" title="Move down" disabled={i === stations.length - 1} onClick={() => void move(station, 1)}>↓</button>
									<button type="button" className="btn small" onClick={() => void start(station)}>Play</button>
									<button type="button" className="icon-btn" title={station.enabled ? 'Disable' : 'Enable'} onClick={() => void toggleEnabled(station)}>
										{station.enabled ? '⏸' : '▶'}
									</button>
									<button
										type="button"
										className="icon-btn"
										title="Delete"
										onClick={() => void del(`/api/radio/stations/${station.id}`).then(load).catch((e: Error) => setToast(e.message))}
									>
										<Icon name="trash" size={13} />
									</button>
								</div>
							))}
						</div>
					)}
					<p className="help" style={{ marginTop: 8 }}>
						Auto-DJ switches to the next station after {2} consecutive failures (configurable in Settings).
					</p>
				</Card>
			</div>
		</>
	);
}

export { formatDuration };
