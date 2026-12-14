/** Classified errors for the media plane. */
export type MediaErrorCode =
	| 'INVALID_URL'
	| 'SSRF_BLOCKED'
	| 'PROXY_UNAVAILABLE'
	| 'PROXY_AUTH_FAILED'
	| 'DNS_FAILED'
	| 'TIMEOUT'
	| 'NETWORK'
	| 'HTTP_ERROR'
	| 'EXTRACTION_FAILED'
	| 'PROVIDER_DISABLED'
	| 'NOT_FOUND'
	| 'GEO_BLOCKED'
	| 'AUTH_REQUIRED'
	| 'UNEXPECTED';

export class MediaError extends Error {
	constructor(
		public code: MediaErrorCode,
		message: string,
		public httpStatus?: number,
		override readonly cause?: unknown,
	) {
		super(message);
		this.name = 'MediaError';
	}
}

export function toMediaError(err: unknown, context: string): MediaError {
	if (err instanceof MediaError) return err;
	const msg = err instanceof Error ? err.message : String(err);
	const lower = msg.toLowerCase();
	if (lower.includes('socks') && (lower.includes('econnrefused') || lower.includes('connect'))) {
		return new MediaError('PROXY_UNAVAILABLE', `Proxy unreachable while ${context}: ${msg}`, undefined, err);
	}
	if (lower.includes('etimedout') || lower.includes('timed out') || lower.includes('timeout')) {
		return new MediaError('TIMEOUT', `Timeout while ${context}: ${msg}`, undefined, err);
	}
	if (lower.includes('enotfound') || lower.includes('dns') || lower.includes('getaddrinfo')) {
		return new MediaError('DNS_FAILED', `DNS resolution failed while ${context}: ${msg}`, undefined, err);
	}
	if (lower.includes('econnrefused') || lower.includes('econnreset') || lower.includes('epipe') || lower.includes('socket')) {
		return new MediaError('NETWORK', `Network error while ${context}: ${msg}`, undefined, err);
	}
	return new MediaError('UNEXPECTED', `${context}: ${msg}`, undefined, err);
}
