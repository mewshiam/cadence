import { useStore } from '../store.tsx';
import { formatDuration, formatTime } from '../api.ts';
import { Badge, Card, Empty, Icon } from '../ui.tsx';

function ts3Badge(connected: boolean, connecting: boolean) {
	if (connected) return <Badge kind="good">Connected</Badge>;
	if (connecting) return <Badge kind="warn">Connecting…</Badge>;
	return <Badge kind="error">Disconnected</Badge>;
}

export function Overview() {
	const { snapshot, activity } = useStore();
	if (!snapshot) {
		return (
			<div className="page-header">
				<div>
					<h1 className="page-title">Overview</h1>
					<p className="page-subtitle">Waiting for bot data…</p>
				</div>
			</div>
		);
	}
	const { ts3, playback, queue, proxy, stats, history } = snapshot;
	const now = playback.now;

	return (
		<>
			<div className="page-header">
				<div>
					<h1 className="page-title">Overview</h1>
					<p className="page-subtitle">
						{ts3.connected ? `${ts3.serverName || ts3.host} — ${ts3.channel?.name ?? 'no channel'}` : 'Not connected to TeamSpeak'}
					</p>
				</div>
				{ts3Badge(ts3.connected, ts3.connecting)}
			</div>

			<div className="grid cols-4" style={{ marginBottom: 16 }}>
				<div className="card stat-card">
					<span className="stat-label">TeamSpeak</span>
					<span className="stat-value">{ts3.connected ? `${ts3.listeners.length}` : '—'}</span>
					<span className="muted">{ts3.connected ? 'users in channel' : ts3.connecting ? 'connecting' : 'offline'}</span>
				</div>
				<div className="card stat-card">
					<span className="stat-label">Queue</span>
					<span className="stat-value">{queue.items.length}</span>
					<span className="muted">{formatDuration(queue.totalSec)} total</span>
				</div>
				<div className="card stat-card">
					<span className="stat-label">Proxy</span>
					<span className="stat-value" style={{ fontSize: 18, lineHeight: 1.4 }}>
						{proxy.enabled ? proxy.protocol.toUpperCase() : 'Off'}
					</span>
					<span className="muted">
						{proxy.enabled ? (proxy.status === 'ok' ? `working (${proxy.endpointRedacted})` : proxy.status) : 'media goes direct'}
					</span>
				</div>
				<div className="card stat-card">
					<span className="stat-label">Uptime</span>
					<span className="stat-value" style={{ fontSize: 20 }}>
						{formatDuration(stats.uptimeSec)}
					</span>
					<span className="muted">{stats.tracksPlayed} tracks this session</span>
				</div>
			</div>

			<div className="grid cols-2">
				<Card title="Now playing">
					{now ? (
						<div className="track-row" style={{ padding: 0 }}>
							{now.item.track.thumbnailUrl ? (
								<img className="thumb" src={`/api/artwork?url=${encodeURIComponent(now.item.track.thumbnailUrl)}`} alt="" />
							) : (
								<div className="thumb placeholder">
									<Icon name="music" size={16} />
								</div>
							)}
							<div className="grow">
								<div className="track-title">{now.item.track.title}</div>
							<div className="track-artist">
									{now.item.track.artist ?? now.item.track.provider} · requested by {now.item.addedBy.name}
								</div>
							</div>
							<span className="faint mono" style={{ fontSize: 12 }}>
								{playback.status === 'radio' ? 'LIVE' : `${formatDuration(now.positionSec)} / ${formatDuration(now.durationSec)}`}
							</span>
						</div>
					) : playback.status === 'radio' && playback.radioStation ? (
						<div className="track-row" style={{ padding: 0 }}>
							<div className="thumb placeholder">📻</div>
							<div className="grow">
								<div className="track-title">{playback.radioTitle || playback.radioStation.name}</div>
								<div className="track-artist">Radio · {playback.radioStation.name}</div>
							</div>
						</div>
					) : (
						<Empty text="Nothing playing — add music on the Player page." />
					)}
					<div className="row" style={{ marginTop: 10, flexWrap: 'wrap', gap: 8 }}>
						<Badge kind="accent">{playback.status}</Badge>
						<Badge>repeat: {playback.repeat}</Badge>
						<Badge>volume {playback.volume}%</Badge>
						<Badge>buffer {Math.round(playback.bufferedMs)}ms</Badge>
					</div>
				</Card>

				<Card title="Channel listeners">
					{ts3.listeners.length === 0 ? (
						<Empty text="Nobody (but the bot) is in the channel." icon="users" />
					) : (
						<table className="table">
							<thead>
								<tr>
									<th>User</th>
									<th>Status</th>
								</tr>
							</thead>
							<tbody>
								{ts3.listeners.map((c) => (
									<tr key={c.uid}>
										<td>{c.nickname}</td>
										<td>
											<span className="row" style={{ gap: 6, flexWrap: 'wrap' }}>
												{c.away ? <Badge kind="warn">away</Badge> : null}
												{c.outputMuted ? <Badge>muted</Badge> : null}
												{!c.away && !c.outputMuted ? <Badge kind="good">listening</Badge> : null}
											</span>
										</td>
									</tr>
								))}
							</tbody>
						</table>
					)}
				</Card>

				<Card title="Upcoming">
					{queue.items.length === 0 ? (
						<Empty text="Queue is empty." icon="list" />
					) : (
						<div>
							{queue.items.slice(0, 5).map((item, i) => (
								<div className="track-row" key={item.id}>
									<span className="faint mono" style={{ width: 20 }}>{i + 1}</span>
									<div className="grow">
										<div className="track-title">{item.track.title}</div>
										<div className="track-artist">{item.track.artist ?? item.track.provider}</div>
									</div>
									<span className="faint mono" style={{ fontSize: 12 }}>{formatDuration(item.track.durationSec)}</span>
								</div>
							))}
							{queue.items.length > 5 ? <p className="faint">…and {queue.items.length - 5} more</p> : null}
						</div>
					)}
				</Card>

				<Card title="Recent activity">
					{activity.length === 0 ? (
						<Empty text="Events will appear here in real time." icon="broadcast" />
					) : (
						<div>
							{activity.slice(0, 8).map((a, i) => (
								<div key={`${a.at}-${i}`} className="row" style={{ gap: 8, padding: '4px 0' }}>
									<span className="faint mono" style={{ fontSize: 12 }}>{formatTime(a.at)}</span>
									<span className="muted grow">{a.text}</span>
								</div>
							))}
						</div>
					)}
				</Card>

				<Card title="System">
					<div className="table-wrap">
						<table className="table">
							<tbody>
								<tr><td className="muted">CPU</td><td className="mono">{stats.cpuPercent}%</td></tr>
								<tr><td className="muted">Memory</td><td className="mono">{stats.memoryMB} MB</td></tr>
								<tr><td className="muted">Provider calls</td><td className="mono">{stats.providerCalls}</td></tr>
								<tr><td className="muted">Proxy requests</td><td className="mono">{stats.proxyRequests} ({stats.proxyRequests && proxy.requestsFailed ? `${proxy.requestsFailed} failed` : '0 failed'})</td></tr>
								<tr><td className="muted">Sidecar restarts</td><td className="mono">{stats.sidecarRestarts}</td></tr>
								<tr><td className="muted">Recently played</td><td>{history[0] ? history[0]!.title : '—'}</td></tr>
							</tbody>
						</table>
					</div>
				</Card>
			</div>
		</>
	);
}
