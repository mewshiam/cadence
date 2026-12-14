export type DetectedSource =
	| { kind: 'provider'; provider: string }
	| { kind: 'search'; query: string };

const YT_HOSTS = ['youtube.com', 'www.youtube.com', 'm.youtube.com', 'music.youtube.com', 'youtu.be'];
const SC_HOSTS = ['soundcloud.com', 'www.soundcloud.com', 'm.soundcloud.com', 'on.soundcloud.com'];
const SPOTIFY_HOSTS = ['open.spotify.com'];

const AUDIO_EXT_RE =
	/\.(mp3|m4a|m4b|aac|ogg|oga|opus|wav|flac|wma|aiff?|mp4|mkv|webm|mov)(\?|#|$)/i;
const PLAYLIST_EXT_RE = /\.(m3u8?|pls|asx|xspf)(\?|#|$)/i;

export function isUrl(input: string): boolean {
	try {
		const url = new URL(input.trim());
		return url.protocol === 'http:' || url.protocol === 'https:';
	} catch {
		return false;
	}
}

/**
 * Automatic source detection (docs/ARCHITECTURE.md §7.1). Never requires
 * the user to name the source.
 */
export function detectSource(input: string, enabled: { youtube: boolean; soundcloud: boolean; direct: boolean; radio: boolean; spotifyMetadata: boolean }): DetectedSource {
	const trimmed = input.trim();
	if (!isUrl(trimmed)) {
		return { kind: 'search', query: trimmed };
	}
	const url = new URL(trimmed);
	const host = url.hostname.toLowerCase();

	if (YT_HOSTS.includes(host) && enabled.youtube) {
		return { kind: 'provider', provider: 'youtube' };
	}
	if (SC_HOSTS.includes(host) && enabled.soundcloud) {
		return { kind: 'provider', provider: 'soundcloud' };
	}
	if (SPOTIFY_HOSTS.includes(host) && enabled.spotifyMetadata) {
		return { kind: 'provider', provider: 'spotify' };
	}
	if (PLAYLIST_EXT_RE.test(url.pathname)) {
		return { kind: 'provider', provider: enabled.radio ? 'radio' : 'direct' };
	}
	if (AUDIO_EXT_RE.test(url.pathname)) {
		return { kind: 'provider', provider: enabled.direct ? 'direct' : enabled.radio ? 'radio' : 'direct' };
	}
	// Unknown http(s) host: hand it to yt-dlp's generic extractor via the
	// "direct" provider first (cheap HEAD), then yt-dlp generic.
	if (enabled.direct) return { kind: 'provider', provider: 'direct' };
	return { kind: 'provider', provider: 'radio' };
}
