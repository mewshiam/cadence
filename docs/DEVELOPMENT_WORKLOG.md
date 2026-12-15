# Development worklog

Rust rewrite of the TeamSpeak 3 music bot ("remove old code and start anew"). The legacy
TypeScript/Node/Docker implementation was deleted in commit `c0bd8bc`; history is preserved.

## Phase 1 — Research and validation (done)

| Topic | Result |
| --- | --- |
| TeamSpeak client library | `tsclientlib` pinned at git revision `ee3bc6f45a7137db7793ba5593a321df400d53e5`, `default-features = false`. It is a native client protocol implementation (no official client, no ServerQuery). |
| Voice framing | Codec `OpusMusic`: one 960-sample (20 ms) stereo 48 kHz Opus frame per voice packet, payload `[u16 packet id][u8 codec][opus data]`. |
| Opus encoder | `rusty-opus` 1.2.1, a pure-Rust port of libopus. Verified in this sandbox: encode/decode of a 440 Hz tone gives 43.5 dB SNR (full pipeline 38.8 dB). |
| SoundCloud | Live check succeeded: `client_id` scraped from `https://a-v2.sndcdn.com/assets/*.js`, then `api-v2.soundcloud.com/resolve` and `/search/tracks`. The progressive stream endpoint is preferred because fMP4 HLS segments cannot be demuxed from a non-seekable stream. |
| YouTube | From this sandbox IP, video playback is refused with "Sign in to confirm you're not a bot" (search still works). Plan: native InnerTube client with a client cascade and `boa_engine` 0.19 for the `sig`/`n` challenges; prefer itag 140 (AAC/MP4 through the range source), itag 251 (WebM/Opus through the WebM demuxer). |
| Dashboard toolchain | `trunk` and the `wasm32-unknown-unknown` target are installed for the Leptos dashboard. |
| Test fixtures | ffmpeg 7.1.5 (`libmp3lame`, `aac`, `libvorbis`, `libopus`, `flac`, `pcm_s16le`) renders the per-format fixtures; the test skips with a notice where ffmpeg is absent. |

## Phase 2 to 4 — Core, storage, network, audio (done)

### cadence-core (commit `7d7e3c7`)
Configuration in TOML with JSON overrides, numeric ranges clamped before deserialisation,
`DataPaths` for `%ProgramData%\ModernTS3MusicBot\{config,data,logs,cache}`, shared models,
the permission system (roles Administrator / Moderator / DJ / Listener, permission sets,
user accounts, team-speak group and unique-id mappings) and the common error type.
12 tests.

### cadence-storage (commit `7d7e3c7`)
SQLx SQLite with embedded migrations. Queue positions are moved with a two-phase negative
shift so the `UNIQUE(position)` constraint never fires. Users, sessions, roles, playlists
(owner scoped, `COLLATE NOCASE` names), radio stations, sound clips, secrets (BLOB),
activity log (bounded to 2000 rows), startup/shutdown records. Backup uses `VACUUM INTO`,
restore attaches the backup and copies every table inside one transaction with rollback.
11 tests, including a file-based backup/restore round trip.

### cadence-net (commit `4aeaba5`)
`MediaHttpClient` is the only way media traffic leaves the process. It disables environment
proxies (`no_proxy`), routes everything through the configured proxy (SOCKS5 with remote
DNS emitted as `socks5h://`, SOCKS5 with local DNS, HTTP, HTTPS, credentials in the URL),
retries with the configured interval, and reports a dead proxy as `Error::Proxy` with the
message that Cadence never connects directly. `ProxyMonitor` publishes the proxy state on a
`watch` channel. The SSRF guard rejects literal private/loopback/link-local/CGNAT addresses
and `localhost`/`.local`/`.internal` names, and resolves names locally unless the proxy does
it remotely. Readers for HLS (live and VOD), ICY (Shoutcast metadata) and DASH (static MPD).
Tests start their own HTTP and SOCKS5 proxies inside the test and prove that requests travel
through them and that a dead proxy is never bypassed. 9 unit + 4 integration tests.

### cadence-audio (commit `8d62c01`)
Decode through Symphonia (MP3, AAC/ADTS, M4A, OGG Vorbis, WAV, FLAC) and rusty-opus for Ogg
Opus and WebM Opus. The WebM demuxer is written in the crate because Symphonia 0.5.5 ships a
Matroska demuxer but no Opus decoder; it handles live clusters of unknown size and all three
lacing modes (Xiph, fixed-size, EBML). `Resampler` converts any input to 48 kHz stereo with
rubato and passes 48 kHz sources through untouched. `LoudnessMeter` implements BS.1770-4
(K-weighting, 400 ms blocks, 75 % overlap, absolute and relative gating); `FrameProcessor`
applies normalisation toward the target loudness with a 0.5 dB per frame slew, the user
volume and a peak limiter. `OpusStreamEncoder` produces the 20 ms stereo packets TeamSpeak
expects. `HttpRangeSource` gives the decoder a seekable file over HTTP range requests made
through the proxy in 256 KiB windows; `StreamMediaSource` adapts live streams.
20 unit tests, one format test that renders and decodes ten fixtures (MP3 stereo/mono, M4A,
AAC, OGG Vorbis, Ogg Opus, WAV stereo/mono, FLAC, WebM Opus) and checks that the 440 Hz
reference tone dominates, and three round-trip tests (SNR 38.8 dB, seeking, unseekable streams).

### cadence-cache
Requested after the first four crates: "make it that the audios get cached for later".
`AudioCache` downloads a provider's stream once through `MediaHttpClient::open_stream` (a
long download without the 30 s total timeout of ordinary requests, cut by a 30 s read
timeout when the server stalls) into `cache/tmp`, then moves it into `cache/media/<shard>/`
with a JSON sidecar (source key, provider, title, container, length, SHA-256, timestamps).
The decoder reads the temporary file while it is still being written (`DownloadingSource`
waits on a condition variable for bytes that are not there yet) and only a complete file
becomes a cache entry, so a partial download can never be mistaken for a whole track. A
download that fails reports its error to the reader instead of an end-of-file, and the
temporary file is removed. Hits are served from disk without any network request; entries
whose length no longer matches their metadata are downloaded again, and `audit()` re-hashes
every entry to find silent corruption. Limits come from the automation settings: a size cap
with least-recently-used eviction, an age limit, and a per-file limit above which files are
played but not kept; entries that are playing are never evicted. `prefetch()` downloads
upcoming queue entries ahead of time. With the cache disabled, files stream through
`HttpRangeSource` (or `StreamMediaSource` for servers without range support) and nothing is
written. `MediaHttpClient::open_stream` and the read timeout were added for this crate.

Two defects found by the tests and fixed: a `match` on a `MutexGuard` temporary re-locked
the in-flight map inside its own `None` arm (deadlock on every cache miss), and
`tokio::fs::File::write_all` returned before the bytes reached the file, so readers saw an
early end-of-file; the downloader now writes a plain file from the blocking pool.
16 tests: download once and hit from disk, decode a cached WAV, playback before the
download finishes, damaged entry re-downloaded, dead proxy reported without contacting the
origin, interrupted download not cached, LRU eviction with in-use protection, age limit,
oversized file played but not kept, prefetch, disabled cache, list/audit/remove/clear,
leftover temporary files removed at startup.

Build note: the sandbox disk filled up with 4.4 GB of build output (160 MB test binaries);
the dev profile now builds without DWARF (`debug = 0`), which keeps the binaries small while
panic messages keep file and line numbers.

## Known limitations at this point

- The WebM path cannot seek (live WebM has no index); seeking is available for every other format.
- The resampler's flush adds up to two chunks (about 40 ms) of silence at the end of a track.
- YouTube provider behaviour is designed but not implemented; the sandbox IP cannot verify playback.
- The cache is not yet connected to a player: providers and playback (next phases) call
  `AudioCache::open`/`prefetch` and the dashboard will expose its statistics and `clear`.

## Not started

`cadence-providers` (YouTube InnerTube, SoundCloud, direct URLs, radio, Spotify metadata,
fallback matching), `cadence-ts3` (connection, identity, channels, chat, reconnect),
`cadence-playback` (queue/player, Auto-DJ, chat commands), `cadence-server` (first-run setup,
sessions, RBAC, CSRF, rate limit, REST + WebSocket, log buffer), `cadence-dashboard` (18
sections in Leptos), `cadence-windows` and the `cadence` binary (tray, SCM service, named-pipe
IPC, single instance, DPAPI secrets, CLI), backups/restore API, update mechanism, soundboard,
TTS, greetings, automation, plugin hooks, the license review, CI, config examples and the
Windows installer/portable build. Nothing has been built or run on Windows yet.
