import { useState } from 'react';
import { useStore } from '../store.tsx';

export function Login() {
	const { login, setToast } = useStore();
	const [username, setUsername] = useState('');
	const [password, setPassword] = useState('');
	const [busy, setBusy] = useState(false);

	const submit = async (e: React.FormEvent) => {
		e.preventDefault();
		setBusy(true);
		try {
			await login(username, password);
		} catch (err) {
			setToast(err instanceof Error ? err.message : 'Login failed');
		} finally {
			setBusy(false);
		}
	};

	return (
		<div className="login-wrap">
			<form className="card login-card" onSubmit={(e) => void submit(e)}>
				<div style={{ display: 'flex', alignItems: 'center', gap: 10, marginBottom: 6 }}>
					<div className="logo" style={{ width: 34, height: 34, borderRadius: 10, background: 'linear-gradient(135deg,#6d6afc,#9b6dfc)', display: 'grid', placeItems: 'center', fontSize: 17 }}>
						🎵
					</div>
					<div>
						<div style={{ fontWeight: 700, fontSize: 19 }}>Cadence</div>
						<div className="muted" style={{ fontSize: 12 }}>TeamSpeak 3 music bot</div>
					</div>
				</div>
				<div className="field" style={{ marginTop: 12 }}>
					<label htmlFor="username">Username</label>
					<input id="username" value={username} onChange={(e) => setUsername(e.target.value)} autoFocus autoComplete="username" />
				</div>
				<div className="field">
					<label htmlFor="password">Password</label>
					<input id="password" type="password" value={password} onChange={(e) => setPassword(e.target.value)} autoComplete="current-password" />
				</div>
				<button className="btn primary" type="submit" disabled={busy || !username || !password}>
					{busy ? 'Signing in…' : 'Sign in'}
				</button>
				<p className="faint" style={{ fontSize: 12, margin: '4px 0 0' }}>
					Default credentials are created on first boot — see the bot log or <code className="inline">data/initial-admin-password.txt</code>.
				</p>
			</form>
		</div>
	);
}
