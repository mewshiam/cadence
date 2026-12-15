# Cadence — native Rust TeamSpeak 3 music bot (work in progress)

Cadence is a rewrite of the music bot as a pure-Rust application: one executable for the
tray application and the Windows service, a Leptos dashboard served from `127.0.0.1`, a
native TeamSpeak 3 client, and a media engine whose traffic always goes through the
configured proxy.

**Status:** the foundation crates are implemented and tested. The TeamSpeak client, the
media providers, the player, the web server, the dashboard and the Windows integration are
not written yet; see [docs/DEVELOPMENT_WORKLOG.md](docs/DEVELOPMENT_WORKLOG.md).

## Workspace

| Crate | Purpose | Tests |
| --- | --- | --- |
| `cadence-core` | configuration, data paths, models, permissions, errors | 12 |
| `cadence-storage` | SQLite (SQLx) schema, queue, users, playlists, backup/restore | 11 |
| `cadence-net` | proxy-enforced `MediaHttpClient`, SSRF guard, HLS / ICY / DASH readers | 13 |
| `cadence-audio` | decoding, WebM demuxing, resampling, loudness, Opus encoding | 24 |

Planned, not yet created: `cadence-providers`, `cadence-ts3`, `cadence-playback`,
`cadence-server`, `cadence-dashboard`, `cadence-windows`, `cadence` (binary).

## Build and test

```sh
cargo build --workspace
cargo test --workspace
```

The format tests in `cadence-audio` need `ffmpeg` on the `PATH` to render their fixtures;
without it they skip with a notice. The proxy tests start their own local HTTP and SOCKS5
proxies and need no network.

## Design rules enforced by code

- All media traffic uses `MediaHttpClient`; a configured proxy that cannot be reached stops
  media playback with an error instead of connecting directly. TeamSpeak traffic will use a
  separate transport that never touches the proxy.
- The audio pipeline is fixed at 48 kHz stereo, 20 ms frames, Opus encoded in pure Rust.
- Secrets, sessions and the dashboard bind to loopback by default.
