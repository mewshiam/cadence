import { useStore } from './store.tsx';
import { post } from './api.ts';
import { Artwork, Icon } from './ui.tsx';
import { formatDuration } from './api.ts';

/** Sticky bottom player bar — the realtime "now playing" surface. */
export function PlayerBar() {
	const { snapshot, setToast } = useStore();
	if (!snapshot) return null;
	const pb = snapshot.playback;
	const now = pb.now;
	const isRadio = pb.status === 'radio' && pb.radioStation;

	const control = async (action: string, body?: unknown, err: (e: Error) => void = () => {}) => {
		try {
			await post(`/api/playback/${action}`, body);
		} catch (e) {
			err(e as Error);
			setToast(e instanceof Error ? e.message : String(e));
		}
	};

	const duration = now?.durationSec;
	const position = now?.positionSec ?? 0;
	const progress = duration ? Math.min(100, (position / duration) * 100) : 0;

	return (
		<footer className="player">
			<div className="art">
				{now ? (
					<Artwork url={now.item.track.thumbnailUrl} title={now.item.track.title} />
				) : (
					<Icon name="music" size={20} />
				)}
			</div>
			<div className="meta grow">
				<div className="row between" style={{ gap: 10 }}>
					<div className="grow">
						<div className="track-title">
							{isRadio ? pb.radioTitle || pb.radioStation?.name : now?.item.track.title ?? 'Nothing playing'}
						</div>
						<div className="track-artist">
							{isRadio ? `📻 ${pb.radioStation?.name}` : now ? now.item.track.artist ?? now.item.track.provider : 'Cadence is idle'}
						</div>
					</div>
					<span className="faint mono" style={{ fontSize: 12 }}>
						{isRadio ? 'LIVE' : `${formatDuration(position)} / ${formatDuration(duration)}`}
					</span>
				</div>
				{!isRadio && now ? (
					<div
						className="progress-bar"
						style={{ marginTop: 6 }}
						onClick={(e) => {
							if (!duration) return;
							const rect = e.currentTarget.getBoundingClientRect();
							const ratio = (e.clientX - rect.left) / rect.width;
							void post('/api/playback/seek', { sec: Math.round(ratio * duration) });
						}}
					>
						<div style={{ width: `${progress}%` }} />
					</div>
				) : null}
			</div>
			<div className="controls">
				<button type="button" className="icon-btn" title="Previous" onClick={() => void control('previous')}>
					<Icon name="previous" size={15} />
				</button>
				{pb.status === 'playing' || pb.status === 'radio' ? (
					<button type="button" className="icon-btn active" title="Pause" onClick={() => void control('pause')}>
						<Icon name="pause" size={15} />
					</button>
				) : (
					<button type="button" className="icon-btn active" title="Play" onClick={() => void control('resume')}>
						<Icon name="play" size={15} />
					</button>
				)}
				<button type="button" className="icon-btn" title="Skip" onClick={() => void control('skip')}>
					<Icon name="skip" size={15} />
				</button>
				<button
					type="button"
					className={`icon-btn ${pb.repeat === 'track' ? 'active' : ''}`}
					title={`Repeat: ${pb.repeat}`}
					onClick={() => void control('repeat', { mode: pb.repeat === 'track' ? 'off' : 'track' })}
				>
					<Icon name="refresh" size={15} />
				</button>
				<button
					type="button"
					className={`icon-btn ${pb.shuffle ? 'active' : ''}`}
					title="Shuffle"
					onClick={() => void control('shuffle', { on: !pb.shuffle })}
				>
					<Icon name="list" size={15} />
				</button>
			</div>
			<div className="volume">
				<Icon name="volume" size={15} />
				<input
					type="range"
					min={0}
					max={150}
					value={pb.volume}
					onChange={(e) => void post('/api/playback/volume', { volume: Number(e.target.value) })}
				/>
				<span className="faint" style={{ minWidth: 34, textAlign: 'right' }}>
					{pb.volume}%
				</span>
			</div>
		</footer>
	);
}
