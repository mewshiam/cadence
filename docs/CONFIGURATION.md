# Configuration

Everything is configurable in the web dashboard (**Settings**, 13 sections) and
persisted in the SQLite database. Environment variables *seed/override* values at
startup — env always wins over dashboard edits (the dashboard shows such fields
as read-only "pinned by environment variable").

## Environment variables (bootstrap)

| Variable | Default | Meaning |
| --- | --- | --- |
| `CADENCE_DATA_DIR` | `./data` | Persistent data dir (db, identity, logs, cache) |
| `CADENCE_LISTEN_HOST` / `CADENCE_LISTEN_PORT` | `0.0.0.0` / `8080` | Dashboard/API bind |
| `CADENCE_INITIAL_ADMIN_PASSWORD` | generated | First-boot admin password (min 8 chars) |
| `CADENCE_TS3_HOST` / `CADENCE_TS3_PORT` | – / `9987` | TeamSpeak server |
| `CADENCE_TS3_NICKNAME` | `Cadence` | Bot nickname |
| `CADENCE_TS3_PASSWORD` | – | Server password |
| `CADENCE_TS3_CHANNEL_PATH` / `CADENCE_TS3_CHANNEL_ID` / `CADENCE_TS3_CHANNEL_PASSWORD` | – | Channel selection |
| `CADENCE_PROXY_ENABLED` | `false` | Route ALL media traffic via proxy |
| `CADENCE_PROXY_PROTOCOL` | `socks5h` | `http` \| `https` \| `socks5` \| `socks5h` (remote DNS) |
| `CADENCE_PROXY_HOST` / `CADENCE_PROXY_PORT` | `host.docker.internal` / `10808` | Proxy endpoint |
| `CADENCE_PROXY_USERNAME` / `CADENCE_PROXY_PASSWORD` | – | Proxy auth |
| `CADENCE_YTDLP_PATH` / `CADENCE_FFMPEG_PATH` / `CADENCE_SIDECAR_BIN` | auto | Binary locations |
| `CADENCE_LOG_LEVEL` | `info` | `debug` \| `info` \| `warn` \| `error` |

## Settings sections (dashboard)

- **General** — nickname, welcome + status messages.
- **TeamSpeak Connection** — host/port/password, auto-reconnect, reconnect
  interval, connect timeout, kick recovery, away-on-idle.
- **Bot Identity** — the persistent TeamSpeak identity (export/import).
- **Channel** — channel path or id, channel password, auto-rejoin, follow-user.
- **Proxy** — full proxy config incl. per-source overrides and test URL.
- **Music Providers** — enable/disable YouTube, SoundCloud, direct URLs, radio,
  Spotify metadata; priority order; timeouts/retries; fallback thresholds
  (auto-play ≥ 0.75, offer alternatives ≥ 0.5); circuit breaker.
- **Audio** — Opus bitrate, channels, volume, loudness normalization (target
  LUFS), jitter buffer, gapless prefetch window.
- **Queue** — max size, per-user pending limit, duplicate policy, history size.
- **Radio & Auto-DJ** — auto-play on empty queue, announcements, reconnects,
  fallback-station switching.
- **Permissions** — default role for unknown TS3 users, vote-skip settings.
- **Chat Commands** — prefix, cooldown, aliases, per-command role overrides.
- **Automatic Behaviors** — pause when alone, resume on return, 24/7 mode,
  state restore, temp cleanup, prefetch, greetings.
- **Advanced** — log level/file, snapshot + stats intervals,
  private-network media fetches (SSRF, admin-only).

## Chat commands

Prefix configurable (default `!`). `!help` lists everything. Highlights:

- `!play <url|query>` `!playnext` `!pause` `!resume` `!stop` `!skip` `!previous`
  `!seek <mm:ss>` `!volume <0-150>` `!nowplaying` (`!np`)
- `!queue` `!clear` `!remove <pos>` `!move <from> <to>` `!shuffle`
  `!repeat <off|track|queue>`
- `!search <query>` + `!pick <n>` · `!vskip` (vote-skip)
- `!playlist [save|load|delete|list] <name> [shuffle]`
- `!radio [list|stop|play <id>]` · `!help` `!stats` `!history` `!ping` `!settings`

## Roles

- **admin** — everything · **moderator** — queue/playlists/radio/settings-view/diag
- **dj** — playback + own playlists + radio · **listener** — request, own queue items
- Custom roles: any subset of the 24 granular permissions (Users & Roles page).
- TS3 users: role = per-uid override, else most powerful mapped server group,
  else the default (listener).
