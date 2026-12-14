import { useCallback, useEffect, useState } from 'react';
import type { LogEntry } from '@cadence/core';
import { useStore } from '../store.tsx';
import { api, formatTime, post, put } from '../api.ts';
import { Badge, Card, Icon, Toggle } from '../ui.tsx';

interface ProxyInfo {
	enabled: boolean;
	protocol: string;
	endpointRedacted: string;
	hasAuth: boolean;
	status: string;
	lastSuccessAt?: number;
	lastError?: string;
	lastErrorAt?: number;
	requests: number;
	requestsFailed: number;
	sourceCounters: Record<string, { requests: number; failed: number }>;
	persisted: { lastSuccessAt: number | null; lastError: string | null; lastErrorAt: number | null };
}

interface Diagnostics {
	mediaThroughProxy: { ok: boolean; latencyMs: number; error?: string; requestsBefore: number; requestsAfter: number; proxyEnabled: boolean };
	sidecarEnv: { running: boolean; pid: number | null; proxyEnvVars: string[] | null; clean: boolean };
	ts3Independent: { connected: boolean; host: string; note: string };
}

const OVERRIDE_SOURCES = ['youtube', 'soundcloud', 'ytdlp', 'direct', 'radio', 'spotify'];

export function ProxyPage() {
	const { snapshot, setToast, hasPermission } = useStore();
	const [info, setInfo] = useState<ProxyInfo | null>(null);
	const [logs, setLogs] = useState<LogEntry[]>([]);
	const [diagnostics, setDiagnostics] = useState<Diagnostics | null>(null);
	const [testing, setTesting] = useState(false);
	const [draft, setDraft] = useState<{ enabled?: boolean; protocol?: string; host?: string; port?: number; username?: string; password?: string }>({});
	const canEdit = hasPermission('proxy.edit');
	const canTest = hasPermission('proxy.test');

	const load = useCallback(async () => {
		try {
			const [i, l] = await Promise.all([api<ProxyInfo>('/api/proxy'), api<{ entries: LogEntry[] }>('/api/proxy/logs')]);
			setInfo(i);
			setLogs(Array.isArray(l?.entries) ? l.entries : []);
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Failed to load proxy info');
		}
	}, [setToast]);

	useEffect(() => {
		void load();
	}, [load]);

	if (!info || !snapshot) return null;
	const current = {
		...snapshot,
	};
	const enabled = draft.enabled ?? info.enabled;
	const protocol = draft.protocol ?? snapshot?.proxy?.protocol ?? 'socks5h';
	// The snapshot redacts credentials; use persisted status for the rest.
	const status = snapshot?.proxy?.status ?? 'unknown';

	const save = async () => {
		try {
			await put('/api/settings/proxy', { values: draft, confirmReconnect: false });
			setDraft({});
			setToast('Proxy settings saved');
			await load();
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Save failed');
		}
	};

	const test = async () => {
		setTesting(true);
		try {
			const res = await post<{ ok: boolean; latencyMs: number; httpStatus?: number; error?: string }>('/api/proxy/test');
			setToast(res.ok ? `Proxy works — ${res.latencyMs} ms via ${protocol} ${info.endpointRedacted}` : `Proxy test failed: ${res.error}`);
			await load();
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Test failed');
		} finally {
			setTesting(false);
		}
	};

	const runDiagnostics = async () => {
		try {
			const res = await post<Diagnostics>('/api/diagnostics/network');
			setDiagnostics(res);
			setToast('Network diagnostics completed');
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Diagnostics failed');
		}
	};

	const dirty = Object.keys(draft).length > 0;

	return (
		<>
			<div className="page-header">
				<div>
					<h1 className="page-title">Proxy &amp; Network</h1>
					<p className="page-subtitle">All music traffic goes through the proxy. TeamSpeak traffic never does.</p>
				</div>
				<span className={`badge ${info.enabled ? (status === 'error' ? 'error' : status === 'ok' ? 'good' : 'warn') : ''}`}>
					{info.enabled ? `${status} · ${info.endpointRedacted}` : 'media goes direct'}
				</span>
			</div>

			<div className="grid cols-2">
				<Card title="Proxy configuration">
					<div className="field" style={{ maxWidth: 480 }}>
						<div className="row between" style={{ marginBottom: 10 }}>
							<span style={{ fontWeight: 600 }}>Enable media proxy</span>
							<Toggle on={enabled} onChange={(v) => setDraft((d) => ({ ...d, enabled: v }))} />
						</div>
						<label>Protocol</label>
						<select value={protocol} onChange={(e) => setDraft((d) => ({ ...d, protocol: e.target.value }))} style={{ marginTop: 4 }}>
							<option value="socks5h">SOCKS5 — remote DNS (socks5h)</option>
							<option value="socks5">SOCKS5 — local DNS</option>
							<option value="http">HTTP</option>
							<option value="https">HTTPS</option>
						</select>
					</div>
					<div className="row" style={{ maxWidth: 480, flexWrap: 'wrap', gap: 10 }}>
						<div className="field grow">
							<label>Host</label>
							<input
								value={draft.host ?? info.endpointRedacted.split(':')[0] ?? ''}
								onChange={(e) => setDraft((d) => ({ ...d, host: e.target.value }))}
							/>
						</div>
						<div className="field" style={{ width: 110 }}>
							<label>Port</label>
							<input
								type="number"
								value={draft.port ?? Number(info.endpointRedacted.split(':')[1] ?? 10808)}
								onChange={(e) => setDraft((d) => ({ ...d, port: Number(e.target.value) }))}
							/>
						</div>
					</div>
					<div className="row" style={{ maxWidth: 480, flexWrap: 'wrap', gap: 10 }}>
						<div className="field grow">
							<label>Username (optional)</label>
							<input value={draft.username ?? ''} onChange={(e) => setDraft((d) => ({ ...d, username: e.target.value }))} placeholder="proxy auth user" />
						</div>
						<div className="field grow">
							<label>Password (optional)</label>
							<input type="password" value={draft.password ?? ''} onChange={(e) => setDraft((d) => ({ ...d, password: e.target.value }))} placeholder="••••••" />
						</div>
					</div>
					<div className="row" style={{ flexWrap: 'wrap' }}>
						{canEdit ? (
							<button type="button" className="btn primary" disabled={!dirty} onClick={() => void save()}>
								{dirty ? 'Save proxy settings' : 'Saved'}
							</button>
						) : null}
						{canTest ? (
							<button type="button" className="btn" disabled={testing} onClick={() => void test()}>
								<Icon name="refresh" size={14} /> {testing ? 'Testing…' : 'Test connection'}
							</button>
						) : null}
					</div>
					<p className="help" style={{ marginTop: 10 }}>
						Inside Docker, <code className="inline">127.0.0.1</code> means the container itself — use <code className="inline">host.docker.internal</code> (or the proxy's container name) to reach a proxy running on the host. See <code className="inline">docs/PROXY.md</code>.
					</p>
				</Card>

				<Card title="Status">
					<table className="table">
						<tbody>
							<tr><td className="muted">State</td><td>{info.enabled ? status : 'disabled'}</td></tr>
							<tr><td className="muted">Endpoint</td><td className="mono">{info.enabled ? info.endpointRedacted : '—'}</td></tr>
							<tr><td className="muted">Authentication</td><td>{info.hasAuth ? <Badge kind="good">enabled</Badge> : 'none'}</td></tr>
							<tr><td className="muted">Last successful connection</td><td className="mono">{info.persisted.lastSuccessAt ? formatTime(info.persisted.lastSuccessAt) : '—'}</td></tr>
							<tr><td className="muted">Last error</td><td className="mono" style={{ color: info.persisted.lastError ? 'var(--error)' : undefined }}>{info.persisted.lastError ?? '—'}</td></tr>
							<tr><td className="muted">Requests (this session)</td><td className="mono">{info.requests} ({info.requestsFailed} failed)</td></tr>
						</tbody>
					</table>
					{Object.keys(info.sourceCounters).length > 0 ? (
						<>
							<p className="card-title" style={{ marginTop: 14 }}>Per-source requests</p>
							<table className="table">
								<tbody>
									{Object.entries(info.sourceCounters).map(([source, c]) => (
										<tr key={source}>
											<td className="mono">{source}</td>
											<td className="mono">{c.requests} ({c.failed} failed)</td>
										</tr>
									))}
								</tbody>
							</table>
						</>
					) : null}
					{canTest ? (
						<button type="button" className="btn" style={{ marginTop: 14 }} onClick={() => void runDiagnostics()}>
							<Icon name="shield" size={14} /> Run network isolation diagnostics
						</button>
					) : null}
				</Card>
			</div>

			{diagnostics ? (
				<Card title="Network isolation diagnostics" style={{ marginTop: 16 }}>
					<table className="table">
						<tbody>
							<tr>
								<td className="muted">1. Media requests through the proxy</td>
								<td>
									{diagnostics.mediaThroughProxy.proxyEnabled ? (
										diagnostics.mediaThroughProxy.ok ? (
											<Badge kind="good">OK — {diagnostics.mediaThroughProxy.latencyMs} ms</Badge>
										) : (
											<Badge kind="error">FAILED — {diagnostics.mediaThroughProxy.error}</Badge>
										)
									) : (
										<Badge kind="warn">Proxy disabled — media goes direct by configuration</Badge>
									)}
								</td>
							</tr>
							<tr>
								<td className="muted">2. Sidecar environment free of proxy variables</td>
								<td>
									{diagnostics.sidecarEnv.proxyEnvVars === null ? (
										<Badge kind="warn">Sidecar not running</Badge>
									) : diagnostics.sidecarEnv.clean ? (
										<Badge kind="good">CLEAN (pid {diagnostics.sidecarEnv.pid})</Badge>
									) : (
										<Badge kind="error">FOUND: {diagnostics.sidecarEnv.proxyEnvVars.join(', ')}</Badge>
									)}
								</td>
							</tr>
							<tr>
								<td className="muted">3. TeamSpeak connection independent of the proxy</td>
								<td>
									{diagnostics.ts3Independent.connected ? (
										<Badge kind="good">Connected directly to {diagnostics.ts3Independent.host}</Badge>
									) : (
										<Badge kind="warn">Not connected (proxy state does not affect it either way)</Badge>
									)}
									<div className="help">{diagnostics.ts3Independent.note}</div>
								</td>
							</tr>
							<tr>
								<td className="muted">4. Fail-closed on proxy outage</td>
								<td>
									<Badge kind="accent">Verified by automated tests</Badge>
									<div className="help">tests/network-isolation.test.ts proves media requests never bypass the proxy (a dead proxy fails the request).</div>
								</td>
							</tr>
						</tbody>
					</table>
				</Card>
			) : null}

			<Card title="Proxy-related logs" style={{ marginTop: 16 }}>
				{logs.length === 0 ? (
					<p className="faint">No proxy log entries yet.</p>
				) : (
					<div className="log-view">
						{logs.slice().reverse().map((entry, i) => (
							<div key={i}>
								<span className="faint">{formatTime(entry.ts)} </span>
								<span className={`log-level ${entry.level}`}>{entry.level.toUpperCase()}</span>
								[{entry.component}] {entry.msg}
							</div>
						))}
					</div>
				)}
			</Card>
		</>
	);
}
