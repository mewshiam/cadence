import { useState } from 'react';
import type { HistoryEntry } from '@cadence/shared';
import { useStore } from '../store.tsx';
import { api, formatDuration, formatTime, post } from '../api.ts';
import { Artwork, Card, Empty, Icon } from '../ui.tsx';

export function History() {
	const { setToast } = useStore();
	const [entries, setEntries] = useState<HistoryEntry[] | null>(null);
	const [offset, setOffset] = useState(0);

	const load = async (newOffset: number) => {
		try {
			const res = await api<HistoryEntry[]>(`/api/history?limit=50&offset=${newOffset}`);
			setEntries(res);
			setOffset(newOffset);
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed to load history');
		}
	};

	if (entries === null) {
		void load(0);
		return null;
	}

	return (
		<>
			<div className="page-header">
				<div>
					<h1 className="page-title">History</h1>
					<p className="page-subtitle">Recently played tracks on this server.</p>
				</div>
			</div>
			<Card>
				{entries.length === 0 ? (
					<Empty text="Nothing has been played yet." icon="history" />
				) : (
					<div>
						{entries.map((entry) => (
							<div className="track-row" key={entry.id}>
								<Artwork url={entry.thumbnailUrl} title={entry.title} />
								<div className="grow">
									<div className="track-title">{entry.title}</div>
									<div className="track-artist">
										{entry.artist ?? 'unknown'} · {entry.provider}
										{entry.addedBy ? ` · by ${entry.addedBy}` : ''}
									</div>
								</div>
								<span className="faint" style={{ fontSize: 12 }}>{formatTime(entry.playedAt)}</span>
								<span className="faint mono" style={{ fontSize: 12, width: 42, textAlign: 'right' }}>
									{formatDuration(entry.durationSec)}
								</span>
								<button
									type="button"
									className="icon-btn"
									title="Play again"
									onClick={() => void post('/api/play', { input: entry.originalUrl }).catch((e: Error) => setToast(e.message))}
								>
									<Icon name="play" size={13} />
								</button>
							</div>
						))}
						<div className="row" style={{ marginTop: 10, justifyContent: 'center' }}>
							<button type="button" className="btn small" disabled={offset === 0} onClick={() => void load(Math.max(0, offset - 50))}>
								← Newer
							</button>
							<button type="button" className="btn small" disabled={entries.length < 50} onClick={() => void load(offset + 50)}>
								Older →
							</button>
						</div>
					</div>
				)}
			</Card>
		</>
	);
}
