# Development Worklog

Cadence — modern TeamSpeak 3 music bot. This log records what was done at each
checkpoint, what was verified, and what remains open.

---

## Phase 1 — Research and architecture — COMPLETE

Decisions locked with the user: Node+TS monorepo, Rust sidecar (tsclientlib),
Phases 1–5 scope, dark modern dashboard, login+roles auth, mocked tests,
name **Cadence**.

- Environment: Node 24.23 (native node:sqlite verified), FFmpeg 7.1.5,
  no Docker daemon (configs authored, not built here), no preinstalled Rust
  (installed stable via rustup).
- Research: TS3AudioBot (OSL-3.0, architecture reference), SinusBot (UX
  reference), Mendil (GPL-3.0, feature reference — native protocol bots are
  viable and current), tsclientlib (MIT/Apache-2.0, master actively
  maintained, voice via `con.send_audio(OutAudio…CodecType::OpusMusic)`,
  identity format `counterVkey`, no auto-reconnect → we implement it).
- **Compile probe** against tsclientlib master: identity roundtrip,
  ConnectOptions, audiopus stereo encoder, C2S audio packet, channel text
  message — `PROBE OK`. Cargo 1.100 fetches git submodules, so a pinned git
  dependency works cleanly.
- Deliverables: `docs/RESEARCH.md`, `docs/ARCHITECTURE.md`.

## Phase 2 — Core application — COMPLETE

- Monorepo: npm workspaces — `packages/{shared,core,ts3,media,playback,server}`,
  `apps/{bot,dashboard}`, plus `sidecar/` Rust crate.
- Core: layered ConfigManager (defaults → DB → env, env-pinned fields,
  validation via a schema shared with the dashboard UI), SQLite storage with
  migrations (users/sessions/playlists/history/radio/queue/settings),
  structured JSON logging with redaction + ring buffer, scrypt passwords,
  PermissionManager (uid overrides, server-group mapping, custom roles).
- ProxyManager: undici ProxyAgent (HTTP/HTTPS) + custom SOCKS5/SOCKS5h
  dispatcher, per-source overrides, SSRF guard, classified errors,
  fail-closed media fetch, yt-dlp `--proxy` mapping.
  **Network isolation suite: 9/9 socket-level tests green** (real local
  SOCKS5 + HTTP proxy fixtures; media through proxy in both DNS modes;
  auth enforced; dead proxy → PROXY_UNAVAILABLE with zero direct fetches;
  per-source overrides; env layering).
- Rust sidecar (`sidecar/`): tsclientlib (pinned rev ee3bc6f) + audiopus,
  SyncConnection-based select loop, length-prefixed IPC, JSON events,
  OpusMusic 20 ms pacer with jitter buffer + watermarks, identity
  generation/persistence, channel/private text, channel move, away,
  connect-timeout watchdog. **Compiles; IPC smoke test passes**
  (ready/pong/identity/state-timeout verified by protocol-level tests;
  pure-Rust crypto, no OpenSSL).

## Phase 3 — Music engine — COMPLETE

- Providers: YouTube, SoundCloud (yt-dlp), Direct (content-type sniff + generic
  fallback), Radio (m3u/pls expansion + ICY), Spotify metadata (oEmbed,
  honestly no native audio), yt-dlp generic catch-all; auto URL detection;
  circuit breaker + per-provider config.
- Resolver + fallback engine: error classification, oEmbed metadata recovery,
  cross-provider search, confidence scoring (0.55 title + 0.25 artist + 0.20
  duration, artist-in-title normalization, plausibility guard ≥ 0.5 title).
  Unit-tested incl. anti-substitution cases.
- FFmpeg pipeline: proxied input → PCM (48 kHz, s16le), loudnorm, live gain,
  backpressure-based pause, ICY demuxer; AudioPipeline verified with a real
  ffmpeg sine-wave decode in tests.
- Queue: limits, per-user caps, duplicates, positions, move/remove, shuffle,
  persistence; auto-play when idle; snapshot/restore with position.
- End-to-end verified in the sandbox: login → play a real remote MP3 →
  position advances → state consistent (found + fixed a position-vs-buffer
  bug and an auto-pause-while-TS3-offline bug this way).

## Phase 4 — Bot functionality — COMPLETE

- 24 chat commands (+aliases/cooldowns/per-command roles), helpful errors,
  vote-skip, playlists (save/load/import/export/shuffle), history, radio
  commands, greetings, auto behaviors (pause-when-alone, resume, 24/7,
  restore, follow-user, cleanup, prefetch).
- Fake-sidecar integration tests: connection lifecycle, channel state,
  listeners, chat command permission flow — 3/3 green.

## Phase 5 — Web dashboard — COMPLETE

- Fastify API: auth (scrypt, cookie sessions, rate limiting with backoff,
  CSRF origin guard), settings (schema-driven, secret redaction,
  reconnect-confirmation), playback/queue/music/search, playlists, radio,
  users/mappings/roles, proxy (status/test/logs), artwork proxy
  (proxy-aware + cached), network diagnostics, logs, backup export/import,
  health. WebSocket realtime with snapshot + granular events.
- React+Vite SPA (dark modern design system, hand-rolled SVG icons, responsive
  to mobile): login, overview, player, playlists, radio, history, proxy
  diagnostics, settings, users/roles, logs, backup, sticky player bar.
  Built (339 KB JS / 103 KB gzip); **visual QA with a headless browser +
  vision model found and fixed real layout bugs** (player bar as flex child,
  UA input styling, sidebar overlap, auth-ready race).
- Full bot smoke test in-sandbox: health, login, play real MP3, state.

## Phase 7 (partial, per scope) — Testing & deployment

- **Test suite: 29/29 green** across 3 files: unit (settings schema/config
  layering/passwords/queue/permissions/match/detect/SSRF/ICY),
  network-isolation (socket-level, 9 tests), fake-sidecar integration
  (TS3 connection, chat commands, ffmpeg audio pipeline).
- Docker: multi-stage Dockerfile (sidecar cross-build for AMD64/ARM64 →
  dashboard → esbuild bot bundle → slim runtime with FFmpeg + venv yt-dlp,
  non-root user, health check), docker-compose.yml (host-gateway mapping,
  unless-stopped, data volume), docker-compose.dev.yml, .env.example.
  **Not build-tested here — the sandbox has no Docker daemon.**
- Docs: README, INSTALL (incl. first-run validation checklist),
  CONFIGURATION, PROXY, BACKUP, TROUBLESHOOTING, ARCHITECTURE, RESEARCH.

## Open / honest limitations

1. **Live TeamSpeak voice validation** — the sidecar speaks the full
   protocol (compile-verified against tsclientlib master; IPC + lifecycle
   verified against a faithful fake), but no real TS3 server existed in this
   sandbox. The INSTALL.md first-run checklist covers validation.
2. **Docker image build** — authored but not built (no Docker daemon here).
3. **YouTube from datacenter IPs** — expected to be bot-challenged
   independently of Cadence (documented in TROUBLESHOOTING.md §4).
4. Out of initial scope (hooks exist, not implemented): soundboard, TTS,
   full plugin system, multi-instance management.

## Release — v0.1.0 pushed to GitHub

- Repository: https://github.com/mewshiam/cadence (branch `main`, commit `2031d11`).
- Pre-push verification re-run after sandbox recycle: typecheck (7 workspaces),
  29/29 tests, dashboard build, esbuild bot bundle, `cargo check` on the
  sidecar (fresh toolchain), boot smoke (health/login/state API).
- GitHub Actions CI added (`.github/workflows/ci.yml`): Node job = npm ci +
  typecheck + full test suite + dashboard build + bot bundle; Rust job =
  release build of the sidecar.
- Secret hygiene: no tokens/credentials in the tree (scan before commit);
  the PAT used for the push was used one-shot and is not stored in
  `.git/config` or any tracked file.
- CI result: first runs failed on runner-specific issues (ffmpeg no longer
  preinstalled on ubuntu-latest; audiopus-sys's vendored CMakeLists rejected
  by CMake ≥ 4) — fixed in commit `4ae18c8` (ffmpeg install step +
  CMAKE_POLICY_VERSION_MINIMUM=3.5, same hardening in the Dockerfile).
  **CI green on GitHub Actions: Node job (typecheck + full test suite +
  dashboard/bot builds) and Rust sidecar release build both pass.**
