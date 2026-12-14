import { useState } from 'react';
import type { QueueItem, SearchResult } from '@cadence/shared';
import { useStore } from '../store.tsx';
import { api, del, formatDuration, post } from '../api.ts';
import { Artwork, Card, Empty, Icon } from '../ui.tsx';

interface PlayResponse {
	added?: { title: string; artist?: string; provider: string; substitutedFrom?: string };
	addedCount?: number;
	total?: number;
	search?: { provider: string; results: SearchResult[] }[];
	offer?: { reason: string; candidates: { result: SearchResult; score: { confidence: number } }[] };
}

export function Player() {
	const { snapshot, setToast, refresh } = useStore();
	const [input, setInput] = useState('');
	const [busy, setBusy] = useState(false);
	const [searchResults, setSearchResults] = useState<{ provider: string; results: SearchResult[] }[]>([]);
	const [offer, setOffer] = useState<PlayResponse['offer'] | null>(null);
	if (!snapshot) return null;
	const queue = snapshot.queue.items;
	const now = snapshot.playback.now;

	const play = async (position?: number) => {
		const value = input.trim();
		if (!value) return;
		setBusy(true);
		setOffer(null);
		try {
			const res = await post<PlayResponse>('/api/play', { input: value, position });
			if (res.search) {
				setSearchResults(res.search);
				setToast('No direct match — pick a search result below');
			} else if (res.offer) {
				setOffer(res.offer);
				setToast('Playback failed — alternatives below');
			} else if (res.added) {
				setInput('');
				setSearchResults([]);
				setToast(
					res.added.substitutedFrom
						? `Fallback: "${res.added.title}" via ${res.added.provider} (original source unavailable)`
						: `Added "${res.added.title}"`,
				);
			} else if (res.addedCount !== undefined) {
				setInput('');
				setToast(`Added ${res.addedCount} tracks`);
			}
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed');
		} finally {
			setBusy(false);
		}
	};

	const pickHandle = async (handle: string, title: string, artist?: string) => {
		try {
			await post('/api/play-handle', { handle, title, artist });
			setSearchResults([]);
			setOffer(null);
			setToast(`Added "${title}"`);
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed');
		}
	};

	const removeItem = async (item: QueueItem) => {
		try {
			await del(`/api/queue/${item.id}`);
			await refresh();
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed');
		}
	};

	return (
		<>
			<div className="page-header">
				<div>
					<h1 className="page-title">Player</h1>
					<p className="page-subtitle">Add YouTube, SoundCloud, radio or direct links — or search by name.</p>
				</div>
			</div>

			<Card style={{ marginBottom: 16 }}>
				<div className="row" style={{ flexWrap: 'wrap' }}>
					<input
						style={{ flex: '1 1 320px' }}
						placeholder="Paste a URL or search for a song…"
						value={input}
						onChange={(e) => setInput(e.target.value)}
						onKeyDown={(e) => {
							if (e.key === 'Enter') void play();
						}}
					/>
					<button type="button" className="btn primary" disabled={busy || !input.trim()} onClick={() => void play()}>
						<Icon name="play" size={15} /> {busy ? 'Resolving…' : 'Play'}
					</button>
					<button
						type="button"
						className="btn"
						disabled={busy || !input.trim()}
						onClick={() => void play(1)}
						title="Add to the front of the queue"
					>
						Play next
					</button>
				</div>
			</Card>

			{offer ? (
				<Card title="Alternatives found" style={{ marginBottom: 16 }}>
					<p className="muted">{offer.reason}</p>
					<div className="search-results">
						{offer.candidates.map((c) => (
							<div className="track-row" key={c.result.handle}>
								<Artwork url={c.result.thumbnailUrl} title={c.result.title} />
								<div className="grow">
									<div className="track-title">{c.result.title}</div>
									<div className="track-artist">
										{c.result.artist ?? c.result.provider} · match {Math.round(c.score.confidence * 100)}%
									</div>
								</div>
								<button type="button" className="btn small" onClick={() => void pickHandle(c.result.handle, c.result.title, c.result.artist)}>
									Play
								</button>
							</div>
						))}
					</div>
				</Card>
			) : null}

			{searchResults.length > 0 ? (
				<Card title="Search results" style={{ marginBottom: 16 }}>
					{searchResults.map((group) => (
						<div key={group.provider} style={{ marginBottom: 10 }}>
							<p className="faint" style={{ margin: '2px 0 4px' }}>{group.provider}</p>
							<div className="search-results">
								{group.results.map((r) => (
									<div className="track-row" key={r.handle}>
										<Artwork url={r.thumbnailUrl} title={r.title} />
										<div className="grow">
											<div className="track-title">{r.title}</div>
											<div className="track-artist">{r.artist ?? r.provider} · {formatDuration(r.durationSec)}</div>
										</div>
										<button type="button" className="btn small" onClick={() => void pickHandle(r.handle, r.title, r.artist)}>
											<Icon name="plus" size={14} /> Queue
										</button>
									</div>
								))}
							</div>
						</div>
					))}
				</Card>
			) : null}

			<Card title={now ? 'Queue — now playing first' : 'Queue'}>
				{now ? (
					<div className="track-row" style={{ background: 'var(--accent-soft)', marginBottom: 6 }}>
						<span className="mono" style={{ width: 20 }}>▶</span>
						<Artwork url={now.item.track.thumbnailUrl} title={now.item.track.title} />
						<div className="grow">
							<div className="track-title">{now.item.track.title}</div>
							<div className="track-artist">
								{now.item.track.artist ?? now.item.track.provider} · requested by {now.item.addedBy.name}
							</div>
						</div>
						<span className="faint mono" style={{ fontSize: 12 }}>
							{formatDuration(now.positionSec)} / {formatDuration(now.durationSec)}
						</span>
					</div>
				) : null}
				{queue.length === 0 ? (
					<Empty text="Queue is empty. Add a link above or search for a song." />
				) : (
					<div>
						{queue.map((item, i) => (
							<div className="track-row" key={item.id} draggable>
								<span className="faint mono" style={{ width: 20 }}>{i + 1}</span>
								<Artwork url={item.track.thumbnailUrl} title={item.track.title} />
								<div className="grow">
									<div className="track-title">{item.track.title}</div>
									<div className="track-artist">{item.track.artist ?? item.track.provider} · by {item.addedBy.name}</div>
								</div>
								<span className="faint mono" style={{ fontSize: 12 }}>{formatDuration(item.track.durationSec)}</span>
								<button
									type="button"
									className="icon-btn"
									title="Play next (move to top)"
									onClick={() => void api(`/api/queue/${item.id}/move`, { method: 'PATCH', body: JSON.stringify({ to: 1 }) })}
								>
									<Icon name="previous" size={13} />
								</button>
								<button type="button" className="icon-btn" title="Remove" onClick={() => void removeItem(item)}>
									<Icon name="trash" size={13} />
								</button>
							</div>
						))}
					</div>
				)}
				{queue.length > 0 ? (
					<div className="row" style={{ marginTop: 10 }}>
						<button
							type="button"
							className="btn danger small"
							onClick={() => void del('/api/queue').then(() => refresh()).catch((e: Error) => setToast(e.message))}
						>
							<Icon name="trash" size={13} /> Clear queue
						</button>
					</div>
				) : null}
			</Card>
		</>
	);
}
