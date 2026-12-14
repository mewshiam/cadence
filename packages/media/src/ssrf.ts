import { lookup } from 'node:dns/promises';
import { isIP } from 'node:net';
import { MediaError } from './errors.js';

const PRIVATE_SUFFIXES = ['.local', '.internal', '.lan', '.localhost', '.home.arpa', '.corp'];

/** Check whether an IPv4/IPv6 literal is in a private/reserved range. */
export function isPrivateAddress(ip: string): boolean {
	if (ip === '::1' || ip === '::') return true;
	if (/^f[cd]/i.test(ip)) return true; // fc00::/7 — unique local
	if (/^fe[89ab]/i.test(ip)) return true; // fe80::/10 — link local
	if (ip.startsWith('::ffff:')) return isPrivateAddress(ip.slice(7));
	if (isIP(ip) === 6) {
		// 64:ff9b::/96 translated addresses map to v4 — treat as its v4 part.
		const mapped = /^64:ff9b::(?:(\d+)\.(\d+)\.(\d+)\.(\d+))$/i.exec(ip);
		if (mapped) {
			const v4 = mapped.slice(1).join('.');
			return isPrivateAddress(v4);
		}
		return false;
	}
	if (isIP(ip) !== 4) return false;
	const [aStr, bStr] = ip.split('.');
	const a = Number(aStr);
	const b = Number(bStr);
	if (a === 0 || a === 10 || a === 127) return true; // this-network, private, loopback
	if (a === 100 && b >= 64 && b <= 127) return true; // CGNAT
	if (a === 169 && b === 254) return true; // link-local
	if (a === 172 && b >= 16 && b <= 31) return true; // private
	if (a === 192 && b === 168) return true; // private
	return false;
}

export interface UrlGuardOptions {
	/** When true, private/loopback destinations are allowed (self-hosted media). */
	allowPrivateNetworks: boolean;
	/** When true, resolve hostnames and check the results (local-DNS mode). */
	resolveDns: boolean;
}

/**
 * Validate a media URL before the media plane fetches it. Throws a
 * classified MediaError for anything unsafe or malformed.
 */
export async function assertSafeMediaUrl(raw: string, opts: UrlGuardOptions): Promise<URL> {
	let url: URL;
	try {
		url = new URL(raw);
	} catch {
		throw new MediaError('INVALID_URL', `Not a valid URL: ${redactUrl(raw)}`);
	}
	if (url.protocol !== 'http:' && url.protocol !== 'https:') {
		throw new MediaError('SSRF_BLOCKED', `Scheme not allowed for media: ${url.protocol}`);
	}
	const port = url.port ? Number(url.port) : url.protocol === 'https:' ? 443 : 80;
	if (port < 1024 && port !== 80 && port !== 443) {
		throw new MediaError('SSRF_BLOCKED', `Port ${port} not allowed for media fetches`);
	}
	if (url.username || url.password) {
		throw new MediaError('INVALID_URL', 'Credentials embedded in media URLs are not supported');
	}
	if (!opts.allowPrivateNetworks) {
		const host = url.hostname.replace(/^\[|\]$/g, '');
		const literal = isIP(host);
		if (literal && isPrivateAddress(host)) {
			throw new MediaError('SSRF_BLOCKED', `Private network address blocked: ${host}`);
		}
		if (!literal) {
			const lowered = host.toLowerCase();
			if (PRIVATE_SUFFIXES.some((sfx) => lowered.endsWith(sfx)) || lowered === 'localhost') {
				throw new MediaError('SSRF_BLOCKED', `Local hostname blocked: ${host}`);
			}
			if (opts.resolveDns) {
				try {
					const records = await lookup(host, { all: true });
					for (const { address } of records) {
						if (isPrivateAddress(address)) {
							throw new MediaError('SSRF_BLOCKED', `${host} resolves to private address ${address}`);
						}
					}
				} catch (err) {
					if (err instanceof MediaError) throw err;
					throw new MediaError('DNS_FAILED', `Could not resolve ${host}`);
				}
			}
		}
	}
	return url;
}

/** Strip credentials and long paths for logs. */
export function redactUrl(raw: string): string {
	try {
		const url = new URL(raw);
		url.username = '';
		url.password = '';
		let s = url.toString();
		if (s.length > 300) s = `${s.slice(0, 300)}…`;
		return s;
	} catch {
		return raw.slice(0, 100);
	}
}
