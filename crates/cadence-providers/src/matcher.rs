//! Deciding whether two tracks from different providers are the same recording.
//!
//! Provider fallback and Spotify links both need this: the bot knows a title, an artist and a
//! duration, and must pick the matching upload on another provider without ever substituting a
//! merely similar track. Every candidate is scored from 0 to 100; the caller accepts it only
//! when the score reaches `providers.fallback_min_confidence`.

use std::collections::HashSet;

use cadence_core::Track;

/// Words that describe the presentation of a track (the video, the cover art...) rather than
/// the recording; they differ freely between providers.
const NOISE: &[&str] = &[
    "official",
    "video",
    "audio",
    "lyrics",
    "lyric",
    "hd",
    "hq",
    "4k",
    "explicit",
    "remastered",
    "visualizer",
    "vevo",
    "topic",
    "videoclip",
    "remaster",
    "remasters",
    "reissue",
    "restored",
];

/// Words that name a different version of a track. Both sides must agree on them, otherwise a
/// remix is accepted for the original song.
const VERSIONS: &[&str] = &[
    "remix",
    "remixes",
    "acoustic",
    "cover",
    "instrumental",
    "karaoke",
    "slowed",
    "sped",
    "extended",
    "reprise",
    "demo",
    "edit",
    "live",
    "version",
    "acapella",
    "mashup",
    "medley",
    "orchestral",
    "clean",
];

/// The facts a match is judged on.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackFacts<'a> {
    pub title: &'a str,
    pub artist: &'a str,
    pub duration_ms: u64,
}

impl<'a> From<&'a Track> for TrackFacts<'a> {
    fn from(track: &'a Track) -> Self {
        Self {
            title: &track.title,
            artist: &track.artist,
            duration_ms: track.duration_ms,
        }
    }
}

fn strip_brackets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' | '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

/// Lowercase words of a text without brackets, punctuation and presentation noise.
fn words(text: &str) -> Vec<String> {
    strip_brackets(text)
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| {
            !word.is_empty()
                && !NOISE.contains(word)
                && !matches!(*word, "feat" | "ft" | "featuring")
        })
        .map(str::to_string)
        .collect()
}

/// A title reduced to the words that identify the recording.
pub fn normalise_title(text: &str) -> String {
    words(text).join(" ")
}

/// An artist name without channel suffixes such as "- Topic" or "VEVO".
pub fn normalise_artist(text: &str) -> String {
    words(text).join(" ")
}

/// Title and artist words. A title given without an artist often carries it in front
/// ("Rick Astley - Never Gonna Give You Up"); use that instead of leaving the artist unknown.
fn split(title: &str, artist: &str) -> (Vec<String>, Vec<String>) {
    let artist = words(artist);
    for separator in [" - ", " — ", " – "] {
        let Some((left, right)) = title.split_once(separator) else {
            continue;
        };
        let left_words = words(left);
        let right_words = words(right);
        if left_words.is_empty() || right_words.is_empty() {
            continue;
        }
        if artist.is_empty() {
            return (right_words, left_words);
        }
        // "Lady Gaga, Ariana Grande - Rain On Me" by "Lady Gaga": the title carries the whole
        // artist line and the track's own name follows the dash.
        let carries_artist = artist.iter().all(|word| left_words.contains(word))
            || left_words.iter().all(|word| artist.contains(word));
        if carries_artist {
            return (right_words, artist);
        }
    }
    (words(title), artist)
}

/// Remove the artist's words from the front of a title when they are all there in order.
fn strip_leading_artist(title: &[String], artist: &[String]) -> Vec<String> {
    match title.strip_prefix(artist) {
        Some(rest) if !rest.is_empty() => rest.to_vec(),
        _ => title.to_vec(),
    }
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut current = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let substitute = previous[j] + usize::from(ca != cb);
            current.push(substitute.min(previous[j + 1] + 1).min(current[j] + 1));
        }
        previous = current;
    }
    previous[b.len()]
}

/// Similarity of two texts (1.0 identical, 0.0 nothing in common): word overlap combined with
/// edit distance, so both a changed word and a misspelling lower the score proportionally.
pub fn text_similarity(a: &str, b: &str) -> f64 {
    let na = normalise_title(a);
    let nb = normalise_title(b);
    if na == nb {
        return 1.0;
    }
    if na.is_empty() || nb.is_empty() {
        return 0.0;
    }
    similarity_of(&na, &nb)
}

fn similarity_of(na: &str, nb: &str) -> f64 {
    if na == nb {
        return 1.0;
    }
    if na.is_empty() || nb.is_empty() {
        return 0.0;
    }
    let ta: HashSet<&str> = na.split_whitespace().collect();
    let tb: HashSet<&str> = nb.split_whitespace().collect();
    let shared = ta.intersection(&tb).count() as f64;
    let dice = 2.0 * shared / (ta.len() + tb.len()) as f64;
    let longest = na.chars().count().max(nb.chars().count()).max(1) as f64;
    let edit = 1.0 - levenshtein(na, nb) as f64 / longest;
    0.5 * dice + 0.5 * edit
}

/// Version words of the whole title, brackets included: "(Kaskade Remix)" is a different
/// recording even though the brackets are ignored for the title itself.
fn version_words(title: &str) -> HashSet<String> {
    title
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| VERSIONS.contains(w))
        .map(str::to_string)
        .collect()
}

fn duration_score(reference: u64, candidate: u64) -> f64 {
    if reference == 0 || candidate == 0 {
        // Unknown lengths are no evidence either way.
        return 0.5;
    }
    match reference.abs_diff(candidate) {
        0..=2_000 => 1.0,
        2_001..=5_000 => 0.9,
        5_001..=15_000 => 0.7,
        15_001..=30_000 => 0.4,
        _ => 0.0,
    }
}

/// How certain it is (0-100) that `candidate` is the same recording as `reference`.
pub fn confidence(reference: &TrackFacts, candidate: &TrackFacts) -> u8 {
    let (reference_title_words, reference_artist_words) = split(reference.title, reference.artist);
    let (candidate_title_words, candidate_artist_words) = split(candidate.title, candidate.artist);

    // Providers often put the artist in front of the title; drop it on both sides so that
    // "Artist - Song" and "Song" compare as equal.
    let reference_title =
        strip_leading_artist(&reference_title_words, &reference_artist_words).join(" ");
    let candidate_title =
        strip_leading_artist(&candidate_title_words, &candidate_artist_words).join(" ");
    let mut title = similarity_of(&reference_title, &candidate_title);

    // A remix, a live recording or a cover is a different track.
    if version_words(reference.title) != version_words(candidate.title) {
        title *= 0.4;
    }

    let artist = if reference_artist_words.is_empty() || candidate_artist_words.is_empty() {
        0.5
    } else {
        let a: HashSet<&str> = reference_artist_words.iter().map(String::as_str).collect();
        let b: HashSet<&str> = candidate_artist_words.iter().map(String::as_str).collect();
        let shared = a.intersection(&b).count() as f64;
        // "A" and "A, B" (a featured guest) name the same main artist.
        let subset = a.is_subset(&b) || b.is_subset(&a);
        let overlap = if subset {
            1.0
        } else {
            2.0 * shared / (a.len() + b.len()) as f64
        };
        overlap.max(similarity_of(
            &reference_artist_words.join(" "),
            &candidate_artist_words.join(" "),
        ))
    };
    let duration = duration_score(reference.duration_ms, candidate.duration_ms);

    let mut score = 60.0 * title + 25.0 * artist + 15.0 * duration;
    // Same title but another artist (a cover, or two songs with the same name) is not a match.
    if artist < 0.3 && title >= 0.8 {
        score *= 0.5;
    }
    // A large length difference means another recording.
    if duration < 0.4 {
        score *= 0.7;
    }
    score.round().clamp(0.0, 100.0) as u8
}

/// Pick the candidate that is most likely the same recording as `reference`, with its score.
pub fn best_match<'a>(
    reference: &TrackFacts,
    candidates: impl IntoIterator<Item = &'a Track>,
) -> Option<(&'a Track, u8)> {
    candidates
        .into_iter()
        .map(|track| (track, confidence(reference, &TrackFacts::from(track))))
        .max_by_key(|(_, score)| *score)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cadence_core::ProviderKind;

    fn score(reference: (&str, &str, u64), candidate: (&str, &str, u64)) -> u8 {
        confidence(
            &TrackFacts {
                title: reference.0,
                artist: reference.1,
                duration_ms: reference.2,
            },
            &TrackFacts {
                title: candidate.0,
                artist: candidate.1,
                duration_ms: candidate.2,
            },
        )
    }

    #[test]
    fn identical_tracks_score_full_confidence() {
        assert_eq!(
            score(
                ("Never Gonna Give You Up", "Rick Astley", 212_000),
                ("Never Gonna Give You Up", "Rick Astley", 212_000)
            ),
            100
        );
    }

    #[test]
    fn presentation_words_and_the_channel_name_do_not_matter() {
        let s = score(
            ("Never Gonna Give You Up", "Rick Astley", 212_000),
            (
                "Rick Astley - Never Gonna Give You Up (Official Video) [4K Remastered]",
                "Rick Astley - Topic",
                213_000,
            ),
        );
        assert!(s >= 90, "score {s}");
        let s = score(
            ("Bohemian Rhapsody", "Queen", 354_000),
            (
                "Queen - Bohemian Rhapsody (Official Video Remastered)",
                "Queen Official",
                355_000,
            ),
        );
        assert!(s >= 90, "score {s}");
    }

    #[test]
    fn a_remaster_is_the_same_recording() {
        // YouTube titles the official upload "Never Gonna Give You Up (2022 Remaster)".
        let s = score(
            ("Never Gonna Give You Up", "Rick Astley", 212_000),
            (
                "Never Gonna Give You Up (2022 Remaster)",
                "Rick Astley",
                213_000,
            ),
        );
        assert!(s >= 95, "score {s}");
    }

    #[test]
    fn a_different_version_is_not_the_same_track() {
        let original = ("Believer", "Imagine Dragons", 204_000);
        let remix = score(
            original,
            ("Believer (Kaskade Remix)", "Imagine Dragons", 210_000),
        );
        let live = score(original, ("Believer (Live)", "Imagine Dragons", 260_000));
        assert!(remix < 70, "remix {remix}");
        assert!(live < 70, "live {live}");
        // The same version on both sides is fine.
        let same = score(
            ("Believer (Kaskade Remix)", "Imagine Dragons", 210_000),
            (
                "Imagine Dragons - Believer (Kaskade Remix)",
                "Imagine Dragons",
                211_000,
            ),
        );
        assert!(same >= 90, "same {same}");
    }

    #[test]
    fn the_same_title_by_another_artist_is_rejected() {
        let s = score(
            ("Hallelujah", "Leonard Cohen", 312_000),
            ("Hallelujah", "Jeff Buckley", 366_000),
        );
        assert!(s < 50, "score {s}");
        let s = score(
            ("Hallelujah", "Leonard Cohen", 312_000),
            (
                "Hallelujah (Official Lyric Video)",
                "Leonard Cohen",
                314_000,
            ),
        );
        assert!(s >= 90, "score {s}");
    }

    #[test]
    fn a_different_length_lowers_the_score() {
        let s = score(("Song", "Artist", 180_000), ("Song", "Artist", 270_000));
        assert!(s < 70, "score {s}");
        let s = score(("Song", "Artist", 180_000), ("Song", "Artist", 182_500));
        assert!(s >= 95, "score {s}");
    }

    #[test]
    fn a_featured_guest_does_not_split_the_artist() {
        let s = score(
            ("Rain On Me", "Lady Gaga, Ariana Grande", 202_000),
            (
                "Lady Gaga, Ariana Grande - Rain On Me (Official Music Video)",
                "Lady Gaga",
                203_000,
            ),
        );
        assert!(s >= 85, "score {s}");
    }

    #[test]
    fn a_title_without_an_artist_lends_its_leading_words() {
        // A direct link has no artist and often no length before it is decoded.
        let s = score(("Artist - Song", "", 0), ("Song", "Artist", 200_000));
        assert!(s >= 70, "score {s}");
    }

    #[test]
    fn normalisation_removes_noise_and_brackets() {
        assert_eq!(normalise_title("Song (Official Video) [Lyrics]"), "song");
        assert_eq!(normalise_artist("Rick Astley - Topic"), "rick astley");
    }

    #[test]
    fn best_match_prefers_the_closest_candidate() {
        let track = |id: &str, title: &str, artist: &str, duration_ms: u64| Track {
            id: id.into(),
            provider: ProviderKind::Youtube,
            title: title.into(),
            artist: artist.into(),
            album: None,
            duration_ms,
            url: String::new(),
            artwork_url: None,
            live: false,
            content_type: None,
        };
        let tracks = vec![
            track("1", "Song (Live)", "Artist", 260_000),
            track("2", "Song", "Artist", 201_000),
            track("3", "Song", "Someone Else", 200_000),
        ];
        let (best, score) = best_match(
            &TrackFacts {
                title: "Song",
                artist: "Artist",
                duration_ms: 200_000,
            },
            &tracks,
        )
        .unwrap();
        assert_eq!(best.id, "2");
        assert!(score >= 95);
    }
}
