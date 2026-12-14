import { randomBytes, scryptSync, timingSafeEqual } from 'node:crypto';

const SCRYPT_N = 16384;
const SCRYPT_r = 8;
const SCRYPT_p = 1;
const KEY_LEN = 64;

/** Hash a password with scrypt. Format: `scrypt$N$r$p$saltHex$hashHex`. */
export function hashPassword(password: string): string {
	const salt = randomBytes(16);
	const hash = scryptSync(password, salt, KEY_LEN, { N: SCRYPT_N, r: SCRYPT_r, p: SCRYPT_p });
	return `scrypt$${SCRYPT_N}$${SCRYPT_r}$${SCRYPT_p}$${salt.toString('hex')}$${hash.toString('hex')}`;
}

/** Constant-time password verification against a hash from `hashPassword`. */
export function verifyPassword(password: string, stored: string): boolean {
	try {
		const parts = stored.split('$');
		if (parts.length !== 6 || parts[0] !== 'scrypt') return false;
		const N = parseInt(parts[1] ?? '0', 10);
		const r = parseInt(parts[2] ?? '0', 10);
		const p = parseInt(parts[3] ?? '0', 10);
		const salt = Buffer.from(parts[4] ?? '', 'hex');
		const expected = Buffer.from(parts[5] ?? '', 'hex');
		if (!N || !r || !p || salt.length === 0 || expected.length === 0) return false;
		const actual = scryptSync(password, salt, expected.length, { N, r, p });
		return timingSafeEqual(actual, expected);
	} catch {
		return false;
	}
}

/** Generate a URL-safe random token (default 256 bits). */
export function generateToken(bytes = 32): string {
	return randomBytes(bytes).toString('base64url');
}

/** Hash a session token for storage (tokens are secrets; store only hashes). */
export function hashToken(token: string): string {
	return scryptSync(token, 'cadence-session', 32, { N: 4096, r: 8, p: 1 }).toString('hex');
}
