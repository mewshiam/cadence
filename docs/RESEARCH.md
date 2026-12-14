# Research Report

Phase 1 research for Cadence — a modern, Docker-based TeamSpeak 3 music bot.
This document records what was studied, what was decided, and why. It was
written before implementation started; every claim below is backed by the
sources listed or by direct experiments performed in the development sandbox.

## 1. Existing bots studied

### 1.1 TS3AudioBot

- Source: <https://github.com/Splamy/TS3AudioBot>
- Language/runtime: C# / .NET
- License: **OSL-3.0**
- What it proves: a fully self-contained TS3 music bot that connects as a
  *normal TeamSpeak client* (it implements the client protocol itself — no
  official TS client binary, no ServerQuery credentials), plays YouTube,
  SoundCloud, radio and local media, supports multiple bot instances, has a
  web API and an extensive command/permission system.
- What we take from it: the *architecture* — a clean separation between
  connection handling, playback pipeline, queue/playlist management and the
  web API; the permission/role model; the general command set. We do **not**
  copy code (OSL-3.0 is a copyleft license; Cadence is a clean-room
  reimplementation of ideas, written from scratch under MIT).

### 1.2 SinusBot

- Source: <https://www.sinusbot.com> (closed source, freeware)
- What it proves: a polished, commercial-grade music bot with a modern web
  interface, script/plugin ecosystem, and multi-instance support. It runs an
  actual (patched) TeamSpeak client under the hood — which is exactly the
  part we replace with a native protocol implementation.
- What we take from it: the *user experience* bar — a dashboard that is the
  central configuration interface, real-time playback state everywhere, and
  instance-level isolation.

### 1.3 Mendil

- Source: <https://github.com/ulaski/mendil> (GPL-3.0), docs:
  <https://ulaski.github.io/mendil/>, announced Nov 2026 on the TeamSpeak
  community forum.
- What it proves: the approach is current and viable — Mendil is a Docker
  self-hosted bot for TS3 *and* TS6, supports song requests (`!play`),
  queue + radio fallback, a web admin panel, permissions mapped from existing
  server groups, and it joins as a normal client without ServerQuery
  credentials. It offers two engines: a headless official client (default)
  and an *experimental* native engine that speaks the protocol itself, with
  CI testing against real TS3 and TS6 servers, including ARM.
- What we take from it: validation that (a) native protocol engines are
  feasible, (b) server-group-mapped permissions are what users expect, and
  (c) "it doesn't need ServerQuery" is a marketable feature. GPL-3.0 — again
  no code reuse, only feature reference.

### 1.4 Other references

- `saecki/ts3musicbot` (Python, uses VLC): early example of the
  subprocess-based media pipeline pattern.
- TS3MusicBot (commercial, <https://www.ts3musicbot.net>): feature reference
  for radio/stream handling and chat commands.

## 2. TeamSpeak client protocol

The hardest part of any TS3 music bot is real voice-channel presence: the bot
must appear in a channel and *send audio* to it. This requires implementing
the TS3 client protocol (UDP voice + encrypted command handshake, identity
handling) — not ServerQuery, which cannot join channels or send voice.

### 2.1 tsclientlib (chosen library)

- Source: <https://github.com/ReSpeak/tsclientlib>, docs:
  <https://docs.rs/tsclientlib>
- Language: Rust. License: **MIT OR Apache-2.0** (permissive — compatible
  with our MIT project and with closed-source forks by users).
- Origin: written by the same team behind TS3AudioBot (ReSpeak / Flakebi /
  Splamy) as the protocol base for the TS3AudioBot v2 rewrite and the Qint
  client.
- Maintenance status: master is actively maintained (modern dependency set —
  `thiserror 2`, `reqwest 0.13`, `rand 0.10`, `base64 0.22`, `hickory 0.26`
  as of 2025/2026). The *published* crates.io release (0.2.0) is old, so we
  consume master via a git dependency. Independent projects (e.g. a 2026
  TS3↔Discord voice bridge discussed on r/teamspeak) confirm it is currently
  usable for full client protocol work including audio.
- Crypto: pure Rust (`aes`, `eax`, `curve25519-dalek-ng`, `num-bigint`,
  `sha2`). No OpenSSL linkage needed (the README's OpenSSL note is outdated
  for master). This keeps the sidecar build portable to ARM64 and musl.
- Limitation found in research: automatic reconnect is *not* built in — we
  implement reconnection ourselves in the sidecar supervisor (watchdog +
  backoff), which we wanted anyway so that the Node core owns policy.

### 2.2 Relevant API surface (verified by reading master source)

- Connection: `Connection::build(addr).identity(id).name(..).channel(path)`
  / `.channel_id(id)`, `.channel_password(..)`, `.password(..)`,
  `.version(..)`, then `.connect()`; readiness via first
  `StreamItem::BookEvents`; bookkeeping state via `con.get_state()`.
- Identity: `Identity::create()` (includes security-level grinding to level
  8); persistence format is the TeamSpeak identity string
  `"<counter>V<base64 key>"` — `Identity::new_from_ts_str()` parses it and
  `format!("{}V{}", id.counter(), id.key().to_ts())` serializes it. The bot's
  identity therefore survives container restarts by storing that string in
  the persistent data directory.
- Voice *sending*: build opus frames with the `audiopus` crate, then
  `OutAudio::new(&AudioData::C2S { id, codec, data })` and
  `con.send_audio(packet)`. Codec `CodecType::OpusMusic` is *stereo 48 kHz,
  optimized for music* — exactly what a music bot needs (voice bots commonly
  use `OpusVoice` mono).
- Frame pacing: TS3 audio is sent in 20 ms frames (`48000 / 50 = 960` samples
  per channel). The sidecar paces encoded frames on a real-time interval,
  decoupled from how fast upstream decoding produces PCM.
- Chat: channel/client text messages via
  `ts_bookkeeping::messages::c2s::OutSendTextMessageMessage` (re-exported
  through `tsclientlib`).
- Events: `StreamItem::{BookEvents, MessageEvent, Audio, IdentityLevel*}`.

### 2.3 Build caveat (submodule)

`ts-bookkeeping` (a dependency of tsclientlib) generates message structs at
build time from `tsproto-structs`, whose declaration files live in a git
submodule (`tsdeclarations`). Cargo does **not** fetch submodules for git
dependencies. Our resolution (verified by a compile probe in the dev
sandbox): vendor the tsclientlib checkout — with submodules — as a git
submodule of the Cadence repo and reference it via cargo `[patch]` path
overrides. This makes `docker build` self-contained and hermetic. Probe
results are recorded in the development worklog.

### 2.4 Alternative rejected: headless official client (SinusBot/Mendil style)

Running the official TS3 client binary headless works but: it is x86-only,
needs X/virtual framebuffer hacks, is hard to containerize cleanly on
ARM64, has licensing constraints on redistributing a patched client, and
gives far less control over the audio pipeline. Native protocol via
tsclientlib is cleaner and multi-arch. (ServerQuery was rejected outright:
it can neither join channels nor send voice.)

## 3. Media extraction stack

### 3.1 yt-dlp (chosen)

- Source: <https://github.com/yt-dlp/yt-dlp>, license: **Unlicense**
  (public domain).
- One subprocess covers YouTube, YouTube Music, SoundCloud, direct media
  URLs and thousands of other sites, with HLS/DASH support. Actively
  maintained; extraction breakage is fixed fast. Python; installs via pip on
  any arch (AMD64/ARM64), satisfying the multi-arch requirement.
- Proxy support: `--proxy` accepts `http://`, `https://`, `socks5://` (local
  DNS) and `socks5h://` (remote DNS resolution) — this maps 1:1 to Cadence's
  proxy configuration, including the "SOCKS5 with remote DNS" mode.
- Design decision: yt-dlp is used for **metadata and stream-URL resolution
  only**. The actual media bytes are downloaded by the Cadence Node process
  itself through the proxy-aware HTTP client (with SSRF validation) and
  piped into FFmpeg over stdin. That keeps *all* media networking in one
  auditable, proxy-enforcing code path — except the yt-dlp extraction
  requests themselves, which are routed via `--proxy`.

### 3.2 FFmpeg

- Used as a subprocess for decoding/processing: `input → s16le PCM @ 48 kHz
  stereo → stdout`. Volume, loudness normalization (`loudnorm`), resampling
  and channel conversion are configured as filter chains. The bot never
  links FFmpeg code; the Debian/Alpine system binary is used (LGPL/GPL
  compliant as a separate process).

### 3.3 Audio path

Node receives PCM from FFmpeg, forwards it to the Rust sidecar over IPC;
the sidecar encodes OpusMusic frames and paces them to TeamSpeak at real
time. Volume changes are applied by adjusting FFmpeg volume + a digital
gain applied to PCM in Node (so it takes effect without restarting the
pipeline), loudness normalization via `loudnorm` on the decode chain.

## 4. Node runtime choices

- **Node 24 LTS** — native `node:sqlite` (verified in the dev sandbox:
  `DatabaseSync` works out of the box on v24.23). No native npm modules are
  required anywhere in the Node stack, which keeps multi-arch Docker builds
  trivial and fast.
- Password hashing: Node's built-in `crypto.scrypt` (memory-hard, no
  dependency).
- HTTP server: **Fastify** + `@fastify/static` + `ws` (WebSocket). One
  process serves the dashboard (a static SPA build), the JSON API, and the
  realtime WebSocket.
- Proxy-aware HTTP client: **undici** — per-request `dispatcher` support
  means proxy routing is explicit and per-call, never process-wide
  (`ProxyAgent` for HTTP(S) proxies, a custom dispatcher for SOCKS5/SOCKS5h
  built on the `socks` package). `fetch` without a dispatcher *cannot* be
  used for media traffic by construction.
- Frontend: **React + Vite** TypeScript SPA (see architecture doc §2 for why
  this replaces the initially suggested Next.js).

## 5. Licensing summary

| Component | License | How we use it |
| --- | --- | --- |
| Cadence code | MIT | our code, written from scratch |
| tsclientlib / tsproto / ts-bookkeeping | MIT OR Apache-2.0 | cargo dependency of sidecar |
| audiopus (Rust opus bindings) | MIT | cargo dependency of sidecar |
| yt-dlp | Unlicense | subprocess |
| FFmpeg | LGPL/GPL (Debian build) | subprocess, unmodified |
| undici / socks / fastify / react | MIT | npm dependencies |
| TS3AudioBot | OSL-3.0 | architecture reference only, no code |
| SinusBot | proprietary freeware | UX reference only, no code |
| Mendil | GPL-3.0 | feature reference only, no code |

Cadence does not bundle or redistribute any TeamSpeak Systems GmbH binaries.

## 6. Sandbox verification notes (honest constraints)

Work was done in a Linux sandbox (2 cores, 4 GB RAM) that has **no Docker
daemon**. Consequences, stated plainly:

- The Dockerfile / docker-compose files are written and reviewed but cannot
  be *built* in this environment. They use only standard, well-established
  base images and build steps (multi-stage: cargo build → node build →
  runtime image).
- The tsclientlib-based sidecar **is** compiled in the sandbox (a probe
  exercising exactly the APIs the sidecar uses, plus the full sidecar
  crate). Runtime voice behaviour against a *real* TeamSpeak server could
  not be exercised here; the sidecar's IPC layer and the Node↔sidecar
  integration are covered by automated tests against a faithful fake
  sidecar. Remaining live-server validation steps are listed in
  `docs/INSTALL.md` (§ "First-run validation") and the worklog.
- Media extraction smoke tests (yt-dlp against YouTube/SoundCloud) are
  attempted from the sandbox where outbound access permits; results are
  recorded in the worklog. YouTube frequently blocks datacenter IPs, so
  provider tests default to *mocked* mode (matching the chosen test depth)
  with an opt-in live mode.
