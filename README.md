# Cadence

A modern, self-hosted **TeamSpeak 3 music bot** with a real-time web dashboard, proxy-separated media networking and an extensible provider architecture.

```
docker compose up -d   →  open http://localhost:8080
```

## Highlights

- **Real TeamSpeak client** — joins your channel as a normal client (no ServerQuery, no admin rights) through a native protocol sidecar; the identity persists across restarts.
- **Proxy-separated networking** — all music traffic (YouTube/SoundCloud/radio/metadata/artwork) flows through your configured proxy (SOCKS5/SOCKS5h/HTTP/HTTPS, with optional auth). TeamSpeak traffic is **always direct**. A dead proxy fails media requests safely — it never silently bypasses.
- **Multiple music sources** — YouTube, YouTube Music, SoundCloud, direct audio URLs (mp3/m4a/ogg/opus/wav…), internet radio with ICY now-playing metadata, HLS/DASH streams, Spotify links (metadata → playable search, honestly no native Spotify audio).
- **Intelligent fallback** — when a provider fails, the bot searches alternatives for the same track, scores title/artist/duration confidence and either substitutes a reliable match (announced in chat) or offers the top candidates to pick from. Unrelated tracks are never substituted.
- **Gapless playback** — FFmpeg decode → PCM → sidecar OpusMusic (stereo 48 kHz) pacer with a jitter buffer, volume/loudness control and next-track prefetching.
- **One shared state** — chat commands (`!play`, `!queue`, `!vskip`, `!playlist`, `!radio`, …) and the web dashboard drive the same playback engine; everything updates live over WebSocket.
- **Permissions** — admin/moderator/dj/listener roles plus custom roles, mapped from TeamSpeak server groups or unique ids, with vote-to-skip.
- **Web dashboard** — dark modern UI: overview stats, player + queue + search, playlists (import/export), radio + Auto-DJ, all settings, users/roles, live logs, proxy diagnostics, backup/restore.
- **Docker-first** — single container, persistent `/data` volume, health checks, `unless-stopped` recovery, AMD64 + ARM64.

## Quick start

```bash
cp .env.example .env          # set your TS3 host + proxy here (optional)
docker compose up -d
docker compose logs cadence | grep -m1 Password   # first-boot admin password
open http://localhost:8080
```

Without a preconfigured proxy, media is fetched directly (explicit configuration — see `docs/PROXY.md` for the mandatory proxy setup and Docker host-gateway notes).

## Repository layout

| Path | Contents |
| --- | --- |
| `apps/bot` | Node composition root (one process: bot + API + dashboard) |
| `apps/dashboard` | React + Vite SPA (dark modern UI) |
| `packages/core` | config layering, SQLite storage, logging, permissions |
| `packages/ts3` | sidecar client, TS3 connection manager, chat commands |
| `packages/media` | proxy manager, providers, resolver/fallback, FFmpeg engine |
| `packages/playback` | queue, playback controller, radio/Auto-DJ |
| `packages/server` | Fastify API + WebSocket + auth + backup |
| `sidecar/` | Rust crate (tsclientlib): connection, opus pacer, IPC |
| `tests/` | unit + socket-level network-isolation + fake-sidecar integration |
| `docs/` | architecture, research, install, configuration, proxy, backup, troubleshooting |

## Documentation

- [Install](docs/INSTALL.md) · [Configuration](docs/CONFIGURATION.md) · [Proxy setup](docs/PROXY.md)
- [Backup & restore](docs/BACKUP.md) · [Troubleshooting](docs/TROUBLESHOOTING.md)
- [Architecture](docs/ARCHITECTURE.md) · [Research](docs/RESEARCH.md) · [Development worklog](DEVELOPMENT_WORKLOG.md)

## Development

```bash
npm install
npm run dev        # bot with hot reload (tsx watch)
cd apps/dashboard && npm run dev   # dashboard with HMR (proxies /api to :8080)
npm test           # full test suite
cargo build --release   # sidecar (in ./sidecar)
```

## License

MIT. Uses tsclientlib (MIT/Apache-2.0), yt-dlp (Unlicense) and FFmpeg as subprocesses. No TeamSpeak Systems GmbH binaries are bundled.
