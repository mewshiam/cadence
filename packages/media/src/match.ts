/**
 * Similarity scoring for the fallback engine
 * (docs/ARCHITECTURE.md §7.2). Guards against substituting unrelated
 * tracks with similar titles.
 */

/** Jaro–Winkler similarity of two strings, [0..1]. */
export function jaroWinkler(a: string, b: string): number {
	if (a === b) return 1;
	if (a.length === 0 || b.length === 0) return 0;
	const matchWindow = Math.max(0, Math.floor(Math.max(a.length, b.length) / 2) - 1);
	const aFlags = new Array<boolean>(a.length).fill(false);
	const bFlags = new Array<boolean>(b.length).fill(false);
	let matches = 0;
	for (let i = 0; i < a.length; i += 1) {
		const start = Math.max(0, i - matchWindow);
		const end = Math.min(b.length - 1, i + matchWindow);
		for (let j = start; j <= end; j += 1) {
			if (bFlags[j] || a[i] !== b[j]) continue;
			aFlags[i] = true;
			bFlags[j] = true;
			matches += 1;
			break;
		}
	}
	if (matches === 0) return 0;
	let transpositions = 0;
	let k = 0;
	for (let i = 0; i < a.length; i += 1) {
		if (!aFlags[i]) continue;
		while (!bFlags[k]) k += 1;
		if (a[i] !== b[k]) transpositions += 1;
		k += 1;
	}
	const m = matches;
	const jaro = (m / a.length + m / b.length + (m - transpositions / 2) / m) / 3;
	let prefix = 0;
	const maxPrefix = Math.min(4, a.length, b.length);
	while (prefix < maxPrefix && a[prefix] === b[prefix]) prefix += 1;
	return jaro + prefix * 0.1 * (1 - jaro);
}

function normalize(s: string): string {
	return s
		.toLowerCase()
		.replace(/\((feat|ft|with)\.?[^)]*\)/g, ' ')
		.replace(/\[[^\]]*\]/g, ' ')
		.replace(/\b(official|music|video|audio|lyrics?|hd|hq|mv)\b/g, ' ')
		.replace(/[^\p{L}\p{N}\s]/gu, ' ')
		.replace(/\s+/g, ' ')
		.trim();
}

function tokens(s: string): Set<string> {
	return new Set(normalize(s).split(' ').filter((t) => t.length > 1));
}

/** Token-set similarity: |intersection| / |union| with ordering bonus. */
export function tokenSetSimilarity(a: string, b: string): number {
	const ta = tokens(a);
	const tb = tokens(b);
	if (ta.size === 0 && tb.size === 0) return 1;
	if (ta.size === 0 || tb.size === 0) return 0;
	let inter = 0;
	for (const t of ta) if (tb.has(t)) inter += 1;
	const union = new Set([...ta, ...tb]).size;
	return inter / union;
}

export function titleSimilarity(a: string, b: string): number {
	const na = normalize(a);
	const nb = normalize(b);
	if (!na || !nb) return 0;
	const blended = 0.6 * tokenSetSimilarity(a, b) + 0.4 * jaroWinkler(na, nb);
	return Math.max(0, Math.min(1, blended));
}

export function artistSimilarity(a: string | undefined, b: string | undefined): number {
	if (!a || !b) return 0.5; // unknown artist: neutral score
	const na = normalize(a).replaceAll(' ', '');
	const nb = normalize(b).replaceAll(' ', '');
	// Channel names often embed the artist ("RickAstleyVEVO").
	if (na.includes(nb) || nb.includes(na)) return 0.7;
	return titleSimilarity(a, b);
}

/**
 * Duration proximity: 1 when |Δ| ≤ 5 s, linear decay to 0 at ±45 s.
 * Unknown durations score 0.5 (neutral).
 */
export function durationSimilarity(a: number | undefined, b: number | undefined): number {
	if (a === undefined || b === undefined) return 0.5;
	const delta = Math.abs(a - b);
	if (delta <= 5) return 1;
	if (delta >= 45) return 0;
	return 1 - (delta - 5) / 40;
}

export interface MatchCandidate {
	title: string;
	artist?: string;
	durationSec?: number;
}

export interface MatchScore {
	confidence: number;
	title: number;
	artist: number;
	duration: number;
}

/** Combined confidence: 0.55 title + 0.25 artist + 0.20 duration. */
export function scoreMatch(target: MatchCandidate, candidate: MatchCandidate): MatchScore {
	// Provider titles frequently embed the artist ("Artist - Title");
	// strip target artist tokens from the candidate title before
	// comparing so those matches are not punished.
	const artistTokens = target.artist ? tokens(target.artist) : new Set<string>();
	const strippedTitle =
		artistTokens.size > 0
			? candidate.title
					.split(/\s+/)
					.filter((word) => !artistTokens.has(word.toLowerCase().replace(/[^\p{L}\p{N}]/gu, '')))
					.join(' ')
			: candidate.title;
	const title = Math.max(titleSimilarity(target.title, candidate.title), titleSimilarity(target.title, strippedTitle));
	const artist = artistSimilarity(target.artist, candidate.artist);
	const duration = durationSimilarity(target.durationSec, candidate.durationSec);
	return {
		confidence: Math.max(0, Math.min(1, 0.55 * title + 0.25 * artist + 0.2 * duration)),
		title,
		artist,
		duration,
	};
}

/**
 * A candidate is acceptable at all only when the title alone is clearly the
 * same song — regardless of the blended confidence. This is the
 * "never substitute unrelated tracks" guard.
 */
export function isPlausibleSameTrack(score: MatchScore): boolean {
	return score.title >= 0.5;
}
