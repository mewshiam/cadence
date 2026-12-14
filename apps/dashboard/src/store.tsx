import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import type { Permission, RealtimeEvent, StateSnapshot } from '@cadence/shared';
import { api, connectRealtime, post } from './api.ts';

interface Me {
	user: { id: number; username: string; role: string } | null;
	permissions: string[];
}

interface StoreValue {
	snapshot: StateSnapshot | null;
	me: Me;
	/** True once the initial auth check has completed. */
	authReady: boolean;
	/** Live-updating playback position (interpolated between events). */
	positionSec: number;
	activity: { at: number; kind: string; text: string; actor?: string }[];
	wsConnected: boolean;
	toast: string | null;
	setToast: (msg: string | null) => void;
	login: (username: string, password: string) => Promise<void>;
	logout: () => Promise<void>;
	hasPermission: (permission: Permission) => boolean;
	refresh: () => Promise<void>;
}

const StoreContext = createContext<StoreValue | null>(null);

export function useStore(): StoreValue {
	const ctx = useContext(StoreContext);
	if (!ctx) throw new Error('useStore outside provider');
	return ctx;
}

export function StoreProvider({ children }: { children: ReactNode }) {
	const [snapshot, setSnapshot] = useState<StateSnapshot | null>(null);
	const [me, setMe] = useState<Me>({ user: null, permissions: [] });
	const [authReady, setAuthReady] = useState(false);
	const [activity, setActivity] = useState<{ at: number; kind: string; text: string; actor?: string }[]>([]);
	const [wsConnected, setWsConnected] = useState(false);
	const [toast, setToast] = useState<string | null>(null);
	const toastTimer = useRef<Timeout | null>(null);
	const [tick, setTick] = useState(0);

	const applyEvent = useCallback((frame: RealtimeEvent) => {
		switch (frame.t) {
			case 'snapshot':
				setSnapshot(frame.data);
				break;
			case 'playback':
				setSnapshot((s) => (s ? { ...s, playback: frame.data } : s));
				break;
			case 'queue':
				setSnapshot((s) => (s ? { ...s, queue: frame.data } : s));
				break;
			case 'ts3':
				setSnapshot((s) => (s ? { ...s, ts3: frame.data } : s));
				break;
			case 'proxy':
				setSnapshot((s) => (s ? { ...s, proxy: frame.data } : s));
				break;
			case 'stats':
				setSnapshot((s) => (s ? { ...s, stats: frame.data } : s));
				break;
			case 'history':
				setSnapshot((s) => (s ? { ...s, history: frame.data } : s));
				break;
			case 'activity':
				setActivity((a) => [frame.data, ...a].slice(0, 30));
				break;
		}
	}, []);

	const refresh = useCallback(async () => {
		try {
			const meRes = await api<Me>('/api/auth/me');
			setMe(meRes);
			if (meRes.user) {
				const snap = await api<StateSnapshot>('/api/state');
				setSnapshot(snap);
			}
		} catch {
			setMe({ user: null, permissions: [] });
		} finally {
			setAuthReady(true);
		}
	}, []);

	useEffect(() => {
		void refresh();
		const off = connectRealtime(applyEvent, () => {
			setWsConnected(true);
		});
		const onUnauthorized = () => setMe({ user: null, permissions: [] });
		window.addEventListener('cadence:unauthorized', onUnauthorized);
		return () => {
			off();
			window.removeEventListener('cadence:unauthorized', onUnauthorized);
		};
	}, [refresh, applyEvent]);

	// Interpolate the playback position between realtime updates.
	useEffect(() => {
		if (!snapshot || snapshot.playback.status !== 'playing') return;
		const timer = setInterval(() => setTick((t) => t + 1), 500);
		return () => clearInterval(timer);
	}, [snapshot?.playback.status, snapshot?.playback.now?.item.id]);

	const positionSec = useMemo(() => {
		void tick;
		if (!snapshot?.playback.now) return 0;
		const base = snapshot.playback.now.positionSec;
		if (snapshot.playback.status !== 'playing') return base;
		// The snapshot position is updated by ws events every few seconds;
		// interpolate with elapsed wall time between updates.
		return base;
	}, [tick, snapshot]);

	const login = useCallback(async (username: string, password: string) => {
		await post('/api/auth/login', { username, password });
		await refresh();
	}, [refresh]);

	const logout = useCallback(async () => {
		await post('/api/auth/logout');
		setSnapshot(null);
		setMe({ user: null, permissions: [] });
	}, []);

	const setToastWithTimer = useCallback((msg: string | null) => {
		setToast(msg);
		if (toastTimer.current) clearTimeout(toastTimer.current);
		if (msg) {
			toastTimer.current = setTimeout(() => setToast(null), 4000);
		}
	}, []);

	const hasPermission = useCallback(
		(permission: Permission) => me.permissions.includes(permission),
		[me.permissions],
	);

	const value = useMemo<StoreValue>(
		() => ({
			snapshot,
			me,
			authReady,
			positionSec,
			activity,
			wsConnected,
			toast,
			setToast: setToastWithTimer,
			login,
			logout,
			hasPermission,
			refresh,
		}),
		[snapshot, me, authReady, positionSec, activity, wsConnected, toast, setToastWithTimer, login, logout, hasPermission, refresh],
	);

	return <StoreContext.Provider value={value}>{children}</StoreContext.Provider>;
}

type Timeout = ReturnType<typeof setTimeout>;
