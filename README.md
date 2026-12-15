# Cadence — native Rust TeamSpeak 3 music bot (work in progress)

Cadence is a rewrite of the music bot as a pure-Rust application: one executable for the
tray application and the Windows service, a Leptos dashboard served from `127.0.0.1`, a
native TeamSpeak 3 client, and a media engine whose traffic always goes through the
configured proxy.

**Status:** the foundation crates and the media providers are implemented and tested. The
TeamSpeak client, the player, the web server, the dashboard and the Windows integration are
not written yet; see [docs/DEVELOPMENT_WORKLOG.md](docs/DEVELOPMENT_WORKLOG.md).

## Workspace

| Crate | Purpose | Tests |
| --- | --- | --- |
| `cadence-core` | configuration, data paths, models, permissions, errors | 12 |
| `cadence-storage` | SQLite (SQLx) schema, queue, users, playlists, backup/restore | 11 |
| `cadence-net` | proxy-enforced `MediaHttpClient`, SSRF guard, HLS / ICY / DASH readers | 13 |
| `cadence-audio` | decoding, WebM demuxing, resampling, loudness, Opus encoding | 24 |
| `cadence-cache` | on-disk cache for downloaded audio: play while downloading, LRU/age limits, prefetch | 19 |
| `cadence-providers` | YouTube, SoundCloud, direct links, radio, Spotify metadata, fallback matching | 43 + 6 live |

Planned, not yet created: `cadence-ts3`, `cadence-playback`, `cadence-server`,
`cadence-dashboard`, `cadence-windows`, `cadence` (binary).

## Build and test

```sh
cargo build --workspace
cargo test --workspace
```

The format tests in `cadence-audio` need `ffmpeg` on the `PATH` to render their fixtures;
without it they skip with a notice. The proxy tests start their own local HTTP and SOCKS5
proxies and need no network.

The live provider tests contact the real services and are skipped by default:

```sh
cargo test -p cadence-providers --test live -- --ignored --nocapture --test-threads=1
```

`CADENCE_PROXY=host:port` sends them through a SOCKS5 proxy, as the bot does by default;
`CADENCE_TEST_PLAYLIST` names the playlist for the playlist test.

## Providers

| Provider | What it does | Stored for later |
| --- | --- | --- |
| YouTube | InnerTube API (several clients, the newest first), search, single videos, playlists; signature challenges are solved by running the player's own script in an embedded JS engine | yes, one audio file per video |
| SoundCloud | track, playlist and search pages through the public client API; tracks arrive as HLS fragments | yes, all fragments in one file |
| Direct links | any audio file URL; the content type is probed before the file extension is trusted | yes |
| Radio | HLS, ICY and plain HTTP streams | never (live) |
| Spotify | track, album and playlist pages are read for title, artist and duration only | no; the audio comes from YouTube or SoundCloud |

When a track is resolved, the providers return where its audio is and how it is delivered
(one file, a list of fragments, an HLS manifest or a live stream). `StreamSource::fetch_request`
turns that into the cache's download request, so every stored track is downloaded once and
played from disk afterwards.

## Design rules enforced by code

- All media traffic uses `MediaHttpClient`; a configured proxy that cannot be reached stops
  media playback with an error instead of connecting directly. TeamSpeak traffic will use a
  separate transport that never touches the proxy.
- The audio pipeline is fixed at 48 kHz stereo, 20 ms frames, Opus encoded in pure Rust.
- Every track is downloaded once and kept in `cache/media` under the data directory, so
  playing it again needs no network. Playback starts before the download finishes, damaged or
  partial files are never used, and the automation settings bound the cache
  (`cache_enabled`, `cache_max_size_mib`, `cache_max_age_hours`, `cache_max_file_mib`,
  `prefetch_upcoming`).
- Spotify links never yield audio from Spotify; the matcher picks the best matching track on
  the enabled providers and the confidence score decides whether it is played.
- Secrets, sessions and the dashboard bind to loopback by default.
