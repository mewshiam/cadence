import type { ReactNode } from 'react';

/** Inline SVG icon set (no icon library dependency). */
const PATHS: Record<string, ReactNode> = {
	home: <path d="M3 10.5 12 3l9 7.5V21h-6v-6H9v6H3v-10.5z" />,
	music: (
		<>
			<path d="M9 18V5l12-2v13" />
			<circle cx="6" cy="18" r="3" />
			<circle cx="18" cy="16" r="3" />
		</>
	),
	list: <path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01" />,
	playlist: (
		<>
			<path d="M21 15V6a2 2 0 0 0-2-2H9" />
			<path d="M5 8V4" />
			<circle cx="5" cy="8" r="2" />
			<path d="M3 12h4v8H3zM11 12h4v8h-4z" />
		</>
	),
	radio: (
		<>
			<circle cx="12" cy="12" r="2" />
			<path d="M16.24 7.76a6 6 0 0 1 0 8.49M7.76 16.24a6 6 0 0 1 0-8.49M19.07 4.93a10 10 0 0 1 0 14.14M4.93 19.07a10 10 0 0 1 0-14.14" />
		</>
	),
	history: (
		<>
			<path d="M3 3v5h5" />
			<path d="M3.05 13A9 9 0 1 0 6 5.3L3 8" />
			<path d="M12 7v5l4 2" />
		</>
	),
	settings: (
		<>
			<circle cx="12" cy="12" r="3" />
			<path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
		</>
	),
	users: (
		<>
			<path d="M17 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2" />
			<circle cx="9" cy="7" r="4" />
			<path d="M23 21v-2a4 4 0 0 0-3-3.87M16 3.13a4 4 0 0 1 0 7.75" />
		</>
	),
	shield: <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />,
	proxy: (
		<>
			<circle cx="12" cy="12" r="10" />
			<path d="M2 12h20M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z" />
		</>
	),
	logs: (
		<>
			<path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" />
			<path d="M14 2v6h6M16 13H8M16 17H8M10 9H8" />
		</>
	),
	backup: (
		<>
			<ellipse cx="12" cy="5" rx="9" ry="3" />
			<path d="M21 12c0 1.66-4 3-9 3s-9-1.34-9-3" />
			<path d="M3 5v14c0 1.66 4 3 9 3s9-1.34 9-3V5" />
		</>
	),
	play: <path d="M6 4l14 8-14 8z" />,
	pause: <path d="M7 5h4v14H7zM13 5h4v14h-4z" />,
	stop: <path d="M6 6h12v12H6z" />,
	skip: <path d="M5 4l10 8-10 8zM17 4h2v16h-2z" />,
	previous: <path d="M19 4l-10 8 10 8zM5 4h2v16H5z" />,
	search: (
		<>
			<circle cx="11" cy="11" r="7" />
			<path d="M21 21l-4.35-4.35" />
		</>
	),
	plus: <path d="M12 5v14M5 12h14" />,
	trash: <path d="M3 6h18M8 6V4a1 1 0 0 1 1-1h6a1 1 0 0 1 1 1v2m2 0v14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2V6" />,
	volume: <path d="M11 5 6 9H2v6h4l5 4V5zM15.5 8.5a5 5 0 0 1 0 7M18.4 5.6a9 9 0 0 1 0 12.8" />,
	logout: <path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4M16 17l5-5-5-5M21 12H9" />,
	refresh: <path d="M23 4v6h-6M1 20v-6h6M3.5 9a9 9 0 0 1 14.85-3.36L23 10M1 14l4.64 4.36A9 9 0 0 0 20.5 15" />,
	upload: <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M17 8l-5-5-5 5M12 3v12" />,
	download: <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3" />,
	broadcast: (
		<>
			<circle cx="12" cy="12" r="2" />
			<path d="M7.8 16.2a6 6 0 0 1 0-8.4M16.2 7.8a6 6 0 0 1 0 8.4M4.9 19.1a10 10 0 0 1 0-14.2M19.1 4.9a10 10 0 0 1 0 14.2" />
		</>
	),
};

export function Icon({ name, size = 18 }: { name: string; size?: number }) {
	return (
		<svg
			width={size}
			height={size}
			viewBox="0 0 24 24"
			fill="none"
			stroke="currentColor"
			strokeWidth="2"
			strokeLinecap="round"
			strokeLinejoin="round"
			aria-hidden
		>
			{PATHS[name] ?? PATHS.home}
		</svg>
	);
}

export function Card({ title, children, style }: { title?: string; children: ReactNode; style?: React.CSSProperties }) {
	return (
		<section className="card" style={style}>
			{title ? <p className="card-title">{title}</p> : null}
			{children}
		</section>
	);
}

export function Toggle({ on, onChange, label }: { on: boolean; onChange: (v: boolean) => void; label?: string }) {
	return (
		<div className="row">
			<button type="button" className={`toggle ${on ? 'on' : ''}`} onClick={() => onChange(!on)} aria-label={label ?? 'toggle'} />
			{label ? <span className="muted">{label}</span> : null}
		</div>
	);
}

export function Badge({ kind, children }: { kind?: 'good' | 'warn' | 'error' | 'accent'; children: ReactNode }) {
	return <span className={`badge ${kind ?? ''}`}>{children}</span>;
}

export function StatusDot({ status }: { status: 'good' | 'warn' | 'error' | 'neutral' }) {
	const kind = status === 'good' ? 'good' : status === 'warn' ? 'warn' : status === 'error' ? 'error' : '';
	return (
		<span className={`badge ${kind}`}>
			<span className="dot" />
		</span>
	);
}

export function Empty({ text, icon = 'music' }: { text: string; icon?: string }) {
	return (
		<div className="empty">
			<div>
				<Icon name={icon} size={30} />
			</div>
			{text}
		</div>
	);
}

export function Artwork({ url, title }: { url?: string; title: string }) {
	if (url) {
		return <img className="thumb" src={`/api/artwork?url=${encodeURIComponent(url)}`} alt="" loading="lazy" />;
	}
	return (
		<div className="thumb placeholder" title={title}>
			<Icon name="music" size={16} />
		</div>
	);
}
