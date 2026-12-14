import { useCallback, useEffect, useState } from 'react';
import type { LogEntry } from '@cadence/core';
import { useStore } from '../store.tsx';
import { api, formatTime } from '../api.ts';
import { Card } from '../ui.tsx';

const LEVELS = ['debug', 'info', 'warn', 'error'] as const;
const COMPONENTS = ['bot', 'ts3', 'sidecar', 'proxy', 'ytdlp', 'media', 'resolver', 'queue', 'playback', 'web', 'cmd', 'config', 'ffmpeg'];

export function Logs() {
	const { setToast, hasPermission } = useStore();
	const [entries, setEntries] = useState<LogEntry[]>([]);
	const [levels, setLevels] = useState<Set<string>>(new Set(['info', 'warn', 'error']));
	const [components, setComponents] = useState<Set<string>>(new Set());
	const [search, setSearch] = useState('');
	const [live, setLive] = useState(true);

	const load = useCallback(async () => {
		if (!hasPermission('logs.view')) return;
		const params = new URLSearchParams();
		if (levels.size > 0 && levels.size < LEVELS.length) params.set('levels', [...levels].join(','));
		if (components.size > 0) params.set('components', [...components].join(','));
		if (search.trim()) params.set('search', search.trim());
		try {
			const res = await api<{ entries: LogEntry[] }>(`/api/logs?${params.toString()}&limit=400`);
			setEntries(res.entries);
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed to load logs');
		}
	}, [hasPermission, levels, components, search, setToast]);

	useEffect(() => {
		void load();
	}, [load]);

	useEffect(() => {
		if (!live) return;
		const timer = setInterval(() => void load(), 2000);
		return () => clearInterval(timer);
	}, [live, load]);

	const toggle = (set: Set<string>, value: string, apply: (s: Set<string>) => void) => {
		const next = new Set(set);
		if (next.has(value)) next.delete(value);
		else next.add(value);
		apply(next);
	};

	return (
		<>
			<div className="page-header">
				<div>
					<h1 className="page-title">Logs</h1>
					<p className="page-subtitle">Live application log with filtering. Sensitive values are redacted at the source.</p>
				</div>
			</div>
			<Card>
				<div className="row" style={{ flexWrap: 'wrap', gap: 6, marginBottom: 12 }}>
					{LEVELS.map((level) => (
						<button
							key={level}
							type="button"
							className={`badge ${levels.has(level) ? 'accent' : ''}`}
							style={{ cursor: 'pointer' }}
							onClick={() => toggle(levels, level, setLevels)}
						>
							{level}
						</button>
					))}
					<span style={{ width: 12 }} />
					{COMPONENTS.map((component) => (
						<button
							key={component}
							type="button"
							className={`badge ${components.has(component) ? 'accent' : ''}`}
							style={{ cursor: 'pointer', fontSize: 11 }}
							onClick={() => toggle(components, component, setComponents)}
						>
							{component}
						</button>
					))}
				</div>
				<div className="row" style={{ flexWrap: 'wrap', marginBottom: 12 }}>
					<input style={{ flex: '1 1 240px' }} placeholder="Search logs…" value={search} onChange={(e) => setSearch(e.target.value)} />
					<button type="button" className={`btn small ${live ? 'primary' : ''}`} onClick={() => setLive(!live)}>
						{live ? '● Live' : 'Paused'}
					</button>
				</div>
				<div className="log-view">
					{entries.length === 0 ? (
						<p className="faint">No log entries match the filter.</p>
					) : (
						[...entries].reverse().map((entry, i) => (
							<div key={`${entry.ts}-${i}`} style={{ display: 'flex', gap: 8 }}>
								<span className="faint" style={{ flexShrink: 0 }}>{formatTime(entry.ts)}</span>
								<span className={`log-level ${entry.level}`} style={{ flexShrink: 0, width: 44 }}>{entry.level.toUpperCase()}</span>
								<span className="faint" style={{ flexShrink: 0, width: 70 }}>[{entry.component}]</span>
								<span className="grow" style={{ wordBreak: 'break-word' }}>
									{entry.msg}
									{entry.data ? <span className="faint"> {JSON.stringify(entry.data)}</span> : null}
								</span>
							</div>
						))
					)}
				</div>
			</Card>
		</>
	);
}
