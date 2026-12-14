import { NavLink, Route, Routes, useNavigate } from 'react-router-dom';
import { useEffect } from 'react';
import { useStore } from './store.tsx';
import { Icon } from './ui.tsx';
import { Login } from './pages/Login.tsx';
import { Overview } from './pages/Overview.tsx';
import { Player } from './pages/Player.tsx';
import { Playlists } from './pages/Playlists.tsx';
import { Radio } from './pages/Radio.tsx';
import { History } from './pages/History.tsx';
import { Settings } from './pages/Settings.tsx';
import { Users } from './pages/Users.tsx';
import { ProxyPage } from './pages/Proxy.tsx';
import { Logs } from './pages/Logs.tsx';
import { Backup } from './pages/Backup.tsx';
import { PlayerBar } from './PlayerBar.tsx';

const NAV = [
	{ to: '/', icon: 'home', label: 'Overview' },
	{ to: '/player', icon: 'music', label: 'Player' },
	{ to: '/playlists', icon: 'playlist', label: 'Playlists' },
	{ to: '/radio', icon: 'radio', label: 'Radio' },
	{ to: '/history', icon: 'history', label: 'History' },
	{ to: '/proxy', icon: 'proxy', label: 'Proxy & Network' },
	{ to: '/settings', icon: 'settings', label: 'Settings' },
	{ to: '/users', icon: 'users', label: 'Users & Roles' },
	{ to: '/logs', icon: 'logs', label: 'Logs' },
	{ to: '/backup', icon: 'backup', label: 'Backup' },
];

export function App() {
	const { me, authReady, snapshot, wsConnected, toast, logout } = useStore();
	const navigate = useNavigate();

	useEffect(() => {
		// Only redirect once the initial auth check completed (avoids a
		// login flash on every full page load).
		if (!authReady) return;
		if (!me.user && location.pathname !== '/login') {
			void navigate('/login');
		}
		if (me.user && location.pathname === '/login') {
			void navigate('/');
		}
	}, [me.user, authReady, navigate]);

	if (!me.user) {
		return (
			<>
				<Login />
				{toast ? <div className="toast">{toast}</div> : null}
			</>
		);
	}

	return (
		<>
			<div className="shell">
				<aside className="sidebar">
				<div className="brand">
					<div className="logo">🎵</div>
					Cadence
				</div>
				{NAV.map((item) => (
					<NavLink key={item.to} to={item.to} className={({ isActive }) => `nav-item ${isActive ? 'active' : ''}`}>
						<Icon name={item.icon} />
						<span className="label">{item.label}</span>
					</NavLink>
				))}
				<div className="spacer" />
				<div className="footer">
					<div className="row" style={{ gap: 6, marginBottom: 8 }}>
						<span className={`badge ${wsConnected ? 'good' : 'warn'}`}>
							<span className="dot" />
							{wsConnected ? 'live' : 'reconnecting'}
						</span>
					</div>
					<div>v{snapshot?.bot.version ?? '—'}</div>
					<button type="button" className="btn ghost small" style={{ marginTop: 8, width: '100%' }} onClick={() => void logout()}>
						<Icon name="logout" size={14} /> Sign out ({me.user.username})
					</button>
				</div>
			</aside>
			<div className="main">
				<Routes>
					<Route path="/" element={<Overview />} />
					<Route path="/player" element={<Player />} />
					<Route path="/playlists" element={<Playlists />} />
					<Route path="/radio" element={<Radio />} />
					<Route path="/history" element={<History />} />
					<Route path="/proxy" element={<ProxyPage />} />
					<Route path="/settings" element={<Settings />} />
					<Route path="/users" element={<Users />} />
					<Route path="/logs" element={<Logs />} />
					<Route path="/backup" element={<Backup />} />
					<Route path="/login" element={<Overview />} />
					<Route path="*" element={<Overview />} />
				</Routes>
			</div>
		</div>
		<PlayerBar />
		{toast ? <div className="toast">{toast}</div> : null}
		</>
	);
}
