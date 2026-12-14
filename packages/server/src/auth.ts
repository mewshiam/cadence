import type { FastifyReply, FastifyRequest } from 'fastify';
import type { UserStore } from '@cadence/core';
import { generateToken } from '@cadence/core';
import type { PermissionManager } from '@cadence/core';
import type { Actor, Permission } from '@cadence/shared';

export const SESSION_COOKIE = 'cadence_session';
export const SESSION_TTL_MS = 30 * 24 * 3600 * 1000;

export interface AuthContext {
	actor: Actor | null;
	permissions: Set<Permission>;
}

declare module 'fastify' {
	interface FastifyRequest {
		auth: AuthContext;
	}
}

/** Extract the session token from the cookie header. */
export function readSessionCookie(req: FastifyRequest): string | null {
	const header = req.headers.cookie;
	if (!header) return null;
	for (const part of header.split(';')) {
		const [name, ...rest] = part.trim().split('=');
		if (name === SESSION_COOKIE) return decodeURIComponent(rest.join('='));
	}
	return null;
}

export function setSessionCookie(reply: FastifyReply, token: string): void {
	reply.header(
		'set-cookie',
		`${SESSION_COOKIE}=${encodeURIComponent(token)}; Path=/; HttpOnly; SameSite=Strict; Max-Age=${SESSION_TTL_MS / 1000}`,
	);
}

export function clearSessionCookie(reply: FastifyReply): void {
	reply.header('set-cookie', `${SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0`);
}

/** Per-IP login attempt rate limiting with exponential backoff. */
export class LoginRateLimiter {
	private attempts = new Map<string, { count: number; blockedUntil: number }>();

	constructor(
		private maxAttempts = 5,
		private windowMs = 60_000,
	) {}

	check(ip: string): { allowed: boolean; retryAfterSec: number } {
		const entry = this.attempts.get(ip);
		if (!entry) return { allowed: true, retryAfterSec: 0 };
		if (entry.blockedUntil > Date.now()) {
			return { allowed: false, retryAfterSec: Math.ceil((entry.blockedUntil - Date.now()) / 1000) };
		}
		return { allowed: true, retryAfterSec: 0 };
	}

	recordFailure(ip: string): void {
		const entry = this.attempts.get(ip) ?? { count: 0, blockedUntil: 0 };
		entry.count += 1;
		if (entry.count >= this.maxAttempts) {
			// Exponential backoff: 30s, 60s, 120s … capped at 15 min.
			const backoff = Math.min(30_000 * 2 ** (entry.count - this.maxAttempts), 15 * 60_000);
			entry.blockedUntil = Date.now() + backoff;
			entry.count = 0;
		}
		this.attempts.set(ip, entry);
	}

	recordSuccess(ip: string): void {
		this.attempts.delete(ip);
	}
}

/** Build the request auth context from the session cookie. */
export function buildAuthContext(
	req: FastifyRequest,
	users: UserStore,
	permissions: PermissionManager,
): AuthContext {
	const token = readSessionCookie(req);
	if (!token) return { actor: null, permissions: new Set() };
	const userId = users.getSessionUser(token);
	if (userId === null) return { actor: null, permissions: new Set() };
	const actor = permissions.webActor(users.findById(userId));
	if (!actor) return { actor: null, permissions: new Set() };
	return { actor, permissions: permissions.permissionsFor(actor) };
}

/** Fastify preHandler that requires a permission. */
export function requirePermission(permission: Permission) {
	return async (req: FastifyRequest, reply: FastifyReply) => {
		if (!req.auth.actor) {
			await reply.code(401).send({ error: 'Authentication required' });
			return;
		}
		if (!req.auth.permissions.has(permission)) {
			await reply.code(403).send({ error: `Missing permission: ${permission}` });
		}
	};
}

/**
 * CSRF defense: state-changing requests must originate from our own origin.
 * The dashboard sends X-Requested-With on mutations and SameSite=Strict
 * cookies already block cross-site sends; this is defense in depth.
 */
export async function originGuard(req: FastifyRequest, reply: FastifyReply): Promise<void> {
	if (req.method === 'GET' || req.method === 'HEAD' || req.method === 'OPTIONS') return;
	const origin = req.headers.origin;
	if (!origin) return; // same-origin fetch without Origin header
	try {
		const originHost = new URL(origin).host;
		const host = req.headers.host ?? '';
		if (originHost !== host) {
			await reply.code(403).send({ error: 'Cross-origin request rejected' });
		}
	} catch {
		await reply.code(403).send({ error: 'Invalid origin' });
	}
}

export function newSessionToken(): string {
	return generateToken(32);
}
