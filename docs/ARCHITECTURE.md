# Cadence Architecture

Cadence is a self-hosted TeamSpeak 3 music bot: one Node.js process (bot
core + web dashboard + API) plus one Rust sidecar process (TeamSpeak client
protocol), deployed as a single Docker container with a persistent data
volume.

This document is the implementation blueprint. It is written in
implementation order: the components described here map 1:1 to packages in
the repository.

## 1. Scope

In scope for the current build (Phases 1–5 of the development plan, plus the
radio subsystem, which is required by the chat command set):

- TeamSpeak 3 connection as a normal client (no ServerQuery, no admin).
- Proxy-separated networking: media traffic via a configurable proxy,
  TeamSpeak traffic always direct.
- Music providers: YouTube (+YouTube Music), SoundCloud, direct audio URLs,
  internet radio, Spotify links as metadata/search (honest: no native
  Spotify audio), with intelligent cross-provider fallback.
- FFmpeg audio processing, Opus (OpusMusic stereo 48 kHz) playback, gapless
  prebuffering.
- Queue, playlists (import/export), history, permissions/roles/users,
  vote-skip, chat commands, automatic behaviors, radio + Auto-DJ.
- Modern dark web dashboard with realtime state (WebSocket), full
  configuration UI, proxy diagnostics, network isolation diagnostics.
- Docker deployment (single `docker compose up -d`), AMD64 + ARM64,
  persistent data, health checks, backup/restore.

Deliberately out of scope for this build, but architecturally provided for
(see §16): soundboard, TTS, a plugin system (the event bus and provider
registry are the extension points), multi-instance management.

## 2. Technology stack and reasoning

| Concern | Choice | Reasoning |
| --- | --- | --- |
| Core language | Node.js 24 LTS + TypeScript | One language across bot core, API and dashboard; excellent subprocess (yt-dlp/FFmpeg) and stream handling; trivial AMD64/ARM64 images. |
| TS3 voice | Rust sidecar on [tsclientlib](https://github.com/ReSpeak/tsclientlib) (MIT/Apache-2.0) | The protocol library behind the TS3AudioBot v2 effort; actively maintained; pure-Rust crypto (no OpenSSL); implements full client protocol incl. voice. Rejected: headless official client (x86-only, licensing, no ARM), ServerQuery (cannot join channels or send voice). |
| Extraction | yt-dlp (Unlicense) as subprocess | Single maintained engine for YouTube/SoundCloud/thousands of sites; proxy-aware via `--proxy` (incl. `socks5h://` remote-DNS); pip-installable on every arch. |
| Audio processing | FFmpeg subprocess → PCM | Reliable decode of every input format; loudness normalization, resampling, gain as filter chains; never linked, only executed. |
| Storage | `node:sqlite` (native in Node 24) | Zero native npm dependencies; real SQL for users/playlists/history/queue; single data dir → trivial backup. Verified available in the dev sandbox (Node 24.23). |
| Web server | Fastify + `@fastify/static` + `ws` | Single process, single port: serves the SPA, JSON API and WebSocket. |
| Proxy client | undici per-request dispatchers + `socks` | Per-call proxy routing (`ProxyAgent` for HTTP(S), custom SOCKS5 dispatcher). No process-wide proxy environment can exist. |
| Dashboard | React 19 + Vite SPA, TypeScript | **Deviation note:** the stack option originally mentioned Next.js; the dashboard is instead a Vite-built React SPA served statically by the bot process. Rationale: the dashboard is fully behind authentication (SSR adds nothing), realtime sync is WebSocket-driven anyway, and it keeps a true single Node process and a much faster/lighter multi-arch Docker build. Same TypeScript stack, same monorepo, no functional loss. |
| Sidecar encoding | `audiopus` (Rust) | libopus bindings used by tsclientlib's own examples; encodes `CodecType::OpusMusic` frames (stereo 48 kHz). |

## 3. System overview

```
┌──────────────────────────── host ────────────────────────────┐
│  docker compose                                                │
│  ┌───────────────────── cadence container ─────────────────┐  │
│  │                                                         │  │
│  │  ┌────────────── Node (bot core, PID 1 supervisor) ───┐  │  │
│  │  │  apps/bot                                            │  │  │
│  │  │                                                     │  │  │
│  │  │  ┌─────────┐ ┌─────────┐ ┌─────────┐ ┌──────────┐  │  │  │
│  │  │  │ config  │ │ storage │ │ events  │ │ logging  │  │  │  │
│  │  │  └─────────┘ └─────────┘ └─────────┘ └──────────┘  │  │  │
│  │  │                                                     │  │  │
│  │  │  ┌──────────────── media plane ─────────────────┐   │  │  │
│  │  │  │ providers (yt-dlp subprocess, fetch) ────────┼───┼──┼──► [MEDIA PROXY] ──► YouTube /
│  │  │  │ resolver + fallback engine                   │   │  │  │      (SOCKS5/HTTP,     SoundCloud /
│  │  │  │ ffmpeg engine (decode→PCM)                   │   │  │  │       127.0.0.1:10808   radio / files
│  │  │  │ playback controller + queue                  │   │  │  │       configurable)
│  │  │  └───────────────────────────────────────────────┘   │  │  │
│  │  │                                                     │  │  │
│  │  │  ┌──────── internal plane ───────────────────────┐   │  │  │
│  │  │  │ Fastify: /api (JSON), / (SPA), /ws (realtime) │◄──┼──┼──┼── dashboard (browser)
│  │  │  └───────────────────────────────────────────────┘   │  │  │  :8080 (configurable)
│  │  │        │ IPC (stdin frames / stdout JSON lines)      │  │  │
│  │  └────────┼─────────────────────────────────────────────┘  │  │
│  │           ▼                                                │  │
│  │  ┌────── Rust sidecar (cadence-ts3) ─────────────────────┐  │  │
│  │  │ tsclientlib: handshake, commands, voice, bookkeeping │  │  │
│  │  │ opus encoder + 20 ms real-time pacer, jitter buffer  │  │  │
│  │  └─────────────────────────────────────────┬────────────┘  │  │
│  │            ALWAYS DIRECT (no proxy)         │               │  │
│  └─────────────────────────────────────────────┼───────────────┘  │
│                                                ▼                  │
│                                     TeamSpeak server :9987/udp    │
│                                     (voice) + :30033 (file)       │
└───────────────────────────────────────────────────────────────────┘
```

Three network planes exist and are enforced by construction (§4):

1. **TeamSpeak plane** — the sidecar opens its own UDP/TCP sockets to the TS3
   server. The sidecar process is spawned with a sanitized environment and
   has no proxy code and no proxy configuration. Nothing in Cadence can
   make this traffic proxied.
2. **Media plane** — every byte of media traffic (extraction requests,
   metadata, artwork, audio streams, radio) flows through code that takes
   an explicit dispatcher argument. There is no fallback path to a direct
   connection: if the proxy is configured and unreachable, media requests
   fail with a classified error while the bot stays connected to TeamSpeak.
3. **Internal plane** — dashboard/API listen on a configurable address
   (default `0.0.0.0:8080` inside the container so it can be published;
   the docs recommend publishing on localhost or a trusted LAN only).

## 4. Network separation design (the critical requirement)

### 4.1 Fail-closed media client

`packages/media/src/proxy.ts` builds exactly one HTTP client per proxy
configuration:

- Proxy disabled → a plain dispatcher (direct connection). This is an
  explicit, logged configuration (`proxy.enabled: false`), never a silent
  fallback.
- Proxy enabled, `http`/`https` → undici `ProxyAgent` (with optional basic
  auth).
- Proxy enabled, `socks5` / `socks5h` → custom undici `Agent` whose
  `connect()` establishes the socket through the `socks` package (with
  optional user/password auth). `socks5h` sends the hostname to the proxy
  (remote DNS); `socks5` resolves locally first (which also enables the
  SSRF private-range check on the resolved address).

All media fetches go through `mediaFetch()`, which takes the URL, validates
it against the SSRF guard, and dispatches via the proxy-aware client. A
plain `fetch(url)` cannot be used for media because no code path imports it
for media — the linter rule `no-restricted-syntax` in the media package
forbids bare `fetch(` in `packages/media/**` (except `mediaFetch` itself).

yt-dlp subprocesses are spawned with an explicit `--proxy` argument derived
from the same configuration (mapping: `http`→`http://`, `https`→`https://`,
`socks5`→`socks5://`, `socks5h`→`socks5h://`, with credentials embedded and
redacted in all logs) and `--socket-timeout`. When the proxy is disabled the
flag is omitted. yt-dlp's environment is otherwise identical to the parent
process, which itself never sets `HTTP(S)_PROXY`/`ALL_PROXY` anywhere.

### 4.2 Sidecar environment hygiene

The sidecar spawn strips `http_proxy`, `https_proxy`, `all_proxy`,
`no_proxy` (any casing) from the child environment and the sidecar binary
contains no proxy code. The integration test suite asserts both facts:
spawning the sidecar (or the fake sidecar) and inspecting
`/proc/<pid>/environ`, and a static check that the media-plane modules are
the only place constructing HTTP clients.

### 4.3 SSRF guard

`mediaFetch` rejects:

- non-`http(s)` schemes,
- hostnames that are IP literals in private/loopback/link-local ranges
  (RFC 1918, 127.0.0.0/8, 169.254.0.0/16, ::1, fc00::/7, and 0.0.0.0),
- hostnames ending in `.local`, `.internal`, `.lan`, `.localhost`,
- and (in `socks5` local-DNS mode) hosts whose resolved addresses fall into
  those ranges,
- ports below 1024 (except 80/443) as defense-in-depth.

The guard is tunable for private deployments (`media.allowPrivateNetworks`
setting, default off, admin-only) and every rejection is logged with the
redacted URL.

### 4.4 Proxy diagnostics

The proxy settings page includes:

- live status (enabled/disabled, protocol, redacted endpoint, auth on/off),
- **Test connection**: performs a real HTTP request to a configurable test
  URL (default `https://example.com`) through the media plane, reporting
  latency, response code, and error classification,
- last successful connection timestamp (persisted),
- proxy-related log tail (pre-filtered),
- **network isolation diagnostic** (§ Testing: `POST /api/diagnostics/network`)
  which checks in one run: (a) media request goes through the proxy (by
  observing traffic counters on the proxy dispatcher before/after), (b) the
  sidecar process environment carries no proxy variables, (c) the sidecar's
  TS3 socket is a direct connection (its remote endpoint does not match the
  proxy), (d) with the proxy deliberately unreachable, a media request fails
  with `PROXY_UNAVAILABLE` and the TS3 connection remains connected.

### 4.5 Docker proxy reachability

A host proxy bound to `127.0.0.1` is unreachable from a container. The
compose file therefore:

- adds `extra_hosts: ["host.docker.internal:host-gateway"]` (works on
  Docker Desktop and modern Docker Engine on Linux),
- defaults `CADENCE_PROXY_HOST` to `host.docker.internal:10808`,
- documents that the host proxy must listen on an interface reachable from
  the container bridge (`0.0.0.0` or the docker bridge IP, not loopback),
- and ships an optional `gost`-based proxy sidecar service in
  `deploy/docker-compose.yml` (commented) for users who want a
  fully containerized proxy chain.

## 5. The Rust sidecar (`sidecar/`)

### 5.1 Responsibilities

- Owns the TeamSpeak connection: handshake, identity, keepalive, bookkeeping
  (client/channel state), reconnect watchdog with exponential backoff,
  kick/ban recovery, channel (re)join, away/status reporting.
- Receives PCM audio (s16le, 48 kHz, stereo) from Node, buffers it in a
  bounded jitter buffer, encodes OpusMusic frames (960 samples/channel =
  20 ms) and paces them to the server in real time.
- Reports events to Node as JSON lines: connection state changes, text
  messages, client enter/leave/move events, channel list, errors, audio
  buffer watermarks.

### 5.2 IPC protocol

Single duplex stdio pipe pair:

- **Node → sidecar (stdin): length-prefixed binary frames.**
  `[u8 frameType][u32 BE length][payload]`
  - `0x01 JSON` — control messages: `{"t":"connect",...}`,
    `{"t":"disconnect"}`, `{"t":"sendChannelText","text":...}`,
    `{"t":"sendPrivateText","clientId":N,"text":...}`,
    `{"t":"moveToChannel","channelId":N}`, `{"t":"stopAudio"}`,
    `{"t":"ping"}`.
  - `0x02 PCM` — audio payload; raw interleaved s16le stereo bytes. Any
    length; the sidecar re-frames into 960-sample chunks.
- **Sidecar → Node (stdout): one JSON object per line** —
  `{"t":"ready"}`, `{"t":"state","connected":true,"channel":{...}}`,
  `{"t":"textMessage","from":{...},"targetMode":"channel","text":...}`,
  `{"t":"clients",...}`, `{"t":"audioBuffer","ms":812,"high":false}`,
  `{"t":"error","code":...}`, `{"t":"pong"}`, etc.
- **Sidecar → Node (stderr): human-readable log lines** (structured
  `tracing` output), which Node forwards into the application log with a
  `sidecar` component tag.

Binary framing on stdin keeps audio and control on one pipe with no
ambiguity; JSON lines on stdout are trivially parseable and testable (the
fake sidecar used by the test suite speaks exactly this protocol).

### 5.3 Identity persistence

On first connect the sidecar (or Node via the API before first start)
creates an identity (`Identity::create()`), exports it as the standard
TeamSpeak identity string `"<counter>V<base64 key>"` and stores it at
`/data/identity.txt` (0600). Every subsequent start reuses it, so the bot
keeps its unique ID, nickname and server-side permissions forever.

### 5.4 Sidecar supervision

Node owns the sidecar lifecycle: spawn → health-wait (`ready`) → use → on
unexpected exit, backoff-restart (0.5 s doubling to max 30 s, reset on 5 min
stability). Connection policy (reconnect interval, timeouts, 24/7 mode,
auto-rejoin channel) is Node-side configuration passed in the `connect`
message; the sidecar executes it. This keeps policy testable in Node.

## 6. Audio pipeline and gapless playback

```
URL/queue item
   │ resolver (yt-dlp -J via proxy) → metadata + direct stream URL
   ▼
mediaFetch(stream URL, proxy) ──► ffmpeg: -i pipe:0 → filters →
                                   -f s16le -ar 48000 -ac 2 pipe:1
                                        │ PCM
                                        ▼
                          Node audio pipeline:
                          gain (volume) · seek/stop control ·
                          backpressure by sidecar watermarks
                                        │ IPC 0x02 frames
                                        ▼
                          sidecar jitter buffer ─► opus 20 ms ─► TS3
```

- **Filters**: `aresample` (48 kHz), channel conversion, `volume` (instant
  user volume), `loudnorm` (two-pass-style single-pass normalization when
  enabled), all configurable (bitrate, sample rate, channels, volume,
  normalization on/off, buffer sizes).
- **Volume**: applied as a digital gain on PCM in Node so changes take
  effect immediately without restarting the pipeline; FFmpeg `volume` filter
  handles the loudnorm interplay.
- **Gapless**: the playback controller starts resolving/decoding the next
  track while the current one still plays (prefetch window configurable,
  default when ≤10 s of audio remain in the buffer). The sidecar buffer
  (default 1.5 s, bounded) smooths the seam; track changeover happens when
  the buffer drains, not by stopping the process first.
- **Backpressure**: the sidecar emits `audioBuffer` watermarks
  (`high` at ~85 %). Node pauses the FFmpeg stdout stream on `high`,
  resumes on low-water; FFmpeg's own pipe backpressure then throttles the
  network read. If the buffer runs dry mid-track, opus frames simply pause
  (no silence injection), which TS3 renders as a short gap rather than an
  error.
- **Seek**: implemented by restarting the decode at `-ss <t>`; queue state
  and buffer are preserved.
- **Position restore**: the current track, position and queue are
  snapshotted to SQLite every 5 s and on track change; on start, if
  `playback.restoreState` is enabled, the queue and current position are
  restored (live radio streams restart from live, not from a position).

## 7. Providers and resolution engine

`packages/media/src/providers/` — each provider implements:

```ts
interface MusicProvider {
  id: string;                       // "youtube" | "soundcloud" | "direct" | "radio"
  canHandle(url: string): boolean;   // cheap URL detection
  resolve(input: ResolveInput): Promise<ResolvedTrack | ResolvedTrack[]>;
  search(query: string, limit): Promise<SearchResult[]>;
}
```

- `youtube` — yt-dlp extractor `youtube*`, videos, mixes, playlists
  (playlist resolution lists entries; `!pick N` or the dashboard inserts).
- `soundcloud` — yt-dlp extractor `soundcloud` (tracks, sets).
- `direct` — any http(s) URL that HEAD/Content-Type suggests is media
  (mp3/m4a/aac/ogg/opus/wav/m3u8/mpd), including direct file links.
- `radio` — stream URLs (audio/*, HLS, icecast/shoutcast `audio/mpeg`
  streams, .m3u/.pls expanded); resolution probes headers, then playback
  is a continuous decode with ICY metadata parsing for now-playing info.
- `spotify` (metadata only) — parses open.spotify.com links, resolves
  track/album/playlist metadata through Spotify's public oEmbed/page
  metadata (no credentials, no audio claims), then hands the
  title/artist to the fallback search engine. If Spotify resolution is
  unavailable the bot says so explicitly.

### 7.1 URL auto-detection

`detectProvider(url)` order: explicit patterns (youtube.com, youtu.be,
music.youtube.com → youtube; soundcloud.com → soundcloud;
open.spotify.com → spotify-metadata; known stream/file extensions and
content types → direct/radio) → otherwise yt-dlp's generic extractor as the
catch-all (it recognizes thousands of sites) → if the input is not a URL at
all, it is a search query.

### 7.2 Fallback engine

When a provider fails or cannot extract, the resolver:

1. classifies the error (network, geo-block, age/auth-gate, private,
   deleted, extractor-broken, timeout),
2. if the track metadata is known, searches alternative providers for the
   same title + artist,
3. scores each candidate: normalized title similarity (token-set + Jaro–
   Winkler blend), artist similarity, duration proximity (|Δ| ≤ 5 s →
   full score, linearly decaying to 0 at ±45 s),
4. `match = 0.55·title + 0.25·artist + 0.20·duration`,
5. if the best match ≥ configured threshold (default 0.75) it plays it and
   announces the substitution ("Fallback: playing X via YouTube because
   SoundCloud was unavailable"); between threshold and 0.5 it presents the
   top 5 candidates for `!pick`; below, it reports "no reliable
   alternative found" with the failure reason.
6. Unrelated tracks are never substituted: the confidence threshold and the
   requirement that title similarity alone must be ≥ 0.5 guard against
   "similar title, different song".

Provider health tracking (per-provider rolling failure window with
circuit-break: open after N consecutive failures, half-open probe after a
cooldown) prevents hammering a dead endpoint; provider priority, enable
flags, per-provider timeout and retry counts are all configurable.

## 8. Queue, playlists, history

- Queue: in-memory authoritative + SQLite snapshot (`queue_items`).
  Operations: play/pause/resume/stop/skip/previous/seek/volume, repeat
  off/track/queue, shuffle (Fisher–Yates on remaining), clear, remove(pos),
  move(from,to), playnext (insert at 1), insert at position, dedup
  (configurable: reject or allow), per-user request limit (default 3
  pending), max queue size (default 200), requester recorded on every item.
- The queue is shared state: chat commands and dashboard actions go through
  the same `PlaybackController` API and the same event bus, so both views
  always agree (single source of truth, no polling).
- Playlists: named lists, owned by a user (or "system"), CRUD + import
  (JSON export format, TS3AudioBot-style URL lists) and export, shuffle-on-
  import option, "play" and "queue" actions.
- History: every played track (played duration ≥ 30 s or completed)
  recorded with requester, timestamps; powers `!history`, recently played
  and the dashboard history view.

## 9. Radio and Auto-DJ

- Station CRUD with presets (name, URL, optional homepage/genre, per-station
  order for fallback chains).
- Auto-DJ: when the queue empties, the controller switches to the radio
  chain (primary station; on disconnect, the next in the chain), and returns
  to music automatically when a track is requested. Both directions are
  announced in channel chat (configurable).
- ICY metadata: `Icy-MetaData: 1` requested; `icy-name/genre` and the
  StreamTitle are parsed and displayed as now-playing.
- Dead-stream detection: reader stalls > N s or socket close → reconnect
  with backoff → next fallback station after M failures.

## 10. Permissions, users, sessions

- Web users: username + scrypt password, roles: `admin`, `moderator`, `dj`,
  `listener` (+ custom roles = permission sets). First boot creates `admin`
  with a generated password (printed once in the log and written to
  `/data/initial-admin-password.txt`).
- TeamSpeak users are keyed by unique client ID (UID). Server-group → role
  mapping (configured in the dashboard); per-UID overrides; unknown UIDs get
  the listener role.
- Permission model: ~30 granular permissions
  (`playback.control`, `queue.add`, `queue.manage`, `playlist.create`,
  `playlist.manageAny`, `radio.manage`, `settings.edit`, `proxy.edit`,
  `users.manage`, `stats.view`, `bot.admin`, …) grouped into the four preset
  roles; custom roles are arbitrary subsets.
- Vote-skip: any listener can `!vskip`; at the configured threshold share of
  channel clients (default >50 %) the track skips; votes are per-UID,
  cleared on track change; requesters of the track may be excluded
  (configurable).
- Sessions: 256-bit random tokens, cookie `cadence_session` (HttpOnly,
  SameSite=Strict), server-side session table with expiry + rotation,
  rate limiting on login (5 attempts/minute/IP + exponential backoff),
  constant-time comparisons everywhere.

## 11. Web API and realtime

- REST under `/api/*` (see `packages/server/src/routes/`): auth, state,
  playback, queue, search, resolve, playlists, radio, history, users,
  settings (per-section GET/PUT with validation + `requiresReconnect`
  flags), proxy (settings + test + logs), logs (tail), diagnostics
  (network isolation), backup (export/import), health (unauthenticated,
  for the Docker healthcheck).
- `GET /api/state` returns the full snapshot (bot status, TS3 status, now
  playing, queue, listeners, proxy status, stats); `POST /api/...` actions
  return the affected snapshot section.
- WebSocket `/ws`: after auth, clients receive the snapshot then granular
  events (`playback`, `queue`, `ts3`, `proxy`, `stats`, `log` tail at
  info level for admins). The dashboard uses a small store that applies
  these events, so chat and web always show the same state.
- All mutating endpoints require the session cookie + an `X-Requested-With`
  header / Origin check (CSRF defense) + the matching permission.

## 12. Storage schema (SQLite, `/data/cadence.db`)

Tables: `schema_version` (migrations), `settings` (key/value, JSON values,
section-scoped), `users`, `web_sessions`, `roles`, `role_permissions`,
`ts3_uid_map` (uid → user/role), `server_group_map`, `playlists`,
`playlist_items`, `queue_items` (snapshot), `history`, `radio_stations`,
`state_snapshot` (current track/position/volume/repeat for restore),
`proxy_state` (last successful connection). All migrations run
transactionally at startup; the whole database is a single file, so backup =
stop + copy the data directory (see BACKUP.md).

## 13. Configuration system

Layered: built-in defaults → `/data/config.json` (editable via dashboard;
the DB is authoritative for runtime settings) → environment variables
(bootstrap concerns: data dir, listen address/port, initial admin password,
proxy host/port/protocol/auth as `CADENCE_PROXY_*`, log level) → CLI flags
(dev). A settings section can declare fields as hot-reloadable (applied
immediately) or `requiresReconnect` (the dashboard shows a confirmation
dialog and the bot applies on reconnect). Nothing user-facing is hardcoded:
prefix, thresholds, limits, audio parameters, timings are all settings.

## 14. Automatic behaviors

All individually configurable: pause when alone in channel (resumes when
listeners return), 24/7 mode (keep playing regardless), auto-reconnect +
auto-rejoin channel, kick/ban recovery, playback state restore on restart,
temp-file cleanup (download cache dir pruned at startup and hourly),
prefetch next track, follow-mode (move the bot when a configured user moves
channels). Every automatic action is logged and shown in the activity feed.

## 15. Logging and monitoring

JSON-lines structured logging to stdout (Docker-friendly) + rolling file in
`/data/logs/`. Levels: trace/debug/info/warn/error; components tagged
(`ts3`, `sidecar`, `media`, `queue`, `web`, `proxy`, `cmd`); sensitive
values (proxy credentials, session tokens, passwords, identity keys) are
redacted by a central formatter. `/api/health` reports per-subsystem
health (process, sidecar, ts3 connection, database, last proxy state) for
the Docker healthcheck and the dashboard status strip. CPU/memory stats via
`process.cpuUsage()`/`os` module.

## 16. Multi-instance readiness

Everything a bot instance owns — configuration view, TS3 connection, queue,
playlists, permissions, proxy settings, audio pipeline — is held behind a
`BotInstance` facade; process-wide singletons are only the logger, the
storage layer and the HTTP server (which routes `/api/instance/<id>/...`).
Today exactly one instance is started (id `default`); the architecture
deliberately avoids globals so that N instances can run in one container
later. Instances share nothing accidental: queues, snapshots and settings
rows are all instance-scoped by the `instance_id` column.

## 17. Testing strategy

- **Unit** (vitest): config layering, queue semantics, permission matrix,
  fallback scoring (incl. anti-substitution cases), URL detection, ICY
  parser, proxy URL mapping, command parser, session/auth, settings
  validation.
- **Socket-level integration (real, not mocked)**: a local SOCKS5 proxy
  server (test fixture) proves media requests travel through the proxy and
  fail closed when it is stopped; a fake sidecar (Node script speaking the
  IPC protocol) exercises the connection manager, reconnect policy and
  chat command flow end-to-end; an FFmpeg sine-wave input proves the PCM
  pipeline, pacing and watermarks with real processes.
- **Provider tests**: mocked yt-dlp output (hermetic, default) + opt-in
  live tests (`CADENCE_LIVE_TESTS=1`) recorded in the worklog.
- **Network isolation suite** (see §4.4): the five required behaviors —
  media via proxy, TS3 TCP/UDP direct, fail-closed on proxy outage, TS3
  unaffected by proxy outage — are asserted with the local proxy fixture
  and the fake sidecar.
- Docker/health: compose config validated with `docker compose config`
  where a daemon is available; documented as build-machine-tested.

## 18. Repository layout

```
├── apps/
│   ├── bot/                 # composition root, supervisor, BotInstance
│   └── dashboard/           # React + Vite SPA (dark modern UI)
├── packages/
│   ├── shared/              # types shared by API, dashboard, tests
│   ├── core/                # config, storage, logging, events
│   ├── ts3/                 # sidecar client, connection manager, chat commands
│   ├── media/               # proxy, providers, resolver, ffmpeg engine
│   ├── playback/            # queue, playback controller, radio, auto behaviors
│   └── server/              # fastify API, auth, websocket, static serving
├── sidecar/                 # Rust crate: cadence-ts3 (tsclientlib + opus + IPC)
├── deploy/                  # Dockerfile, compose files, entrypoint
├── docs/                    # research, architecture, install, config, proxy, backup, troubleshooting
├── scripts/                 # build/dev/test scripts (dev-sidecar fake, etc.)
├── tests/                   # cross-package integration tests + fixtures
└── DEVELOPMENT_WORKLOG.md   # phase-by-phase checkpoint log (kept current)
```
