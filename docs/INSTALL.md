# Installation

## Option A — Docker (recommended)

Requirements: Docker Engine 20.10+ with the compose plugin, ~1 GB RAM.

```bash
git clone <this repo> cadence && cd cadence
cp .env.example .env       # optional: preconfigure TS3 + proxy
docker compose up -d --build
```

1. **Get the admin password** (first boot only):
   `docker compose logs cadence | grep -m1 Password`
   (also written to `data/initial-admin-password.txt` inside the volume —
   set `CADENCE_INITIAL_ADMIN_PASSWORD` to choose it yourself.)
2. Open **http://localhost:8080** (or `CADENCE_HTTP_PORT`) and sign in.
3. Configure your TeamSpeak server: **Settings → TeamSpeak Connection**
   (host, port, nickname, channel path/id, passwords) → *Save & reconnect*.
4. The bot joins as a normal client with its own persistent identity.

### ARM64

The image builds on ARM64 out of the box (rust cross-compilation included).

## Option B — from source (no Docker)

Requirements: Node.js ≥ 24, Rust toolchain, FFmpeg, Python 3 + pip.

```bash
npm install
(cd sidecar && cargo build --release)
pip install yt-dlp                     # and point CADENCE_YTDLP_PATH at it
(cd apps/dashboard && npm run build)   # builds the SPA the bot serves
npm run dev                            # or: npm run build -w apps/bot && node apps/bot/dist/app.js
```

## First-run validation checklist

Run through this once against your real server:

1. `GET /api/health` → all subsystems `ok` (except teamspeak until configured).
2. **Proxy & Network page** → *Test connection* and *Run network isolation diagnostics*
   (media through proxy, sidecar env clean, TS3 independent).
3. In TeamSpeak: the bot appears in your channel; `!ping` answers in channel chat.
4. `!play <youtube url>` — audio should start within a few seconds.
5. `!play <soundcloud url>`, a direct mp3 URL, and a radio stream URL.
6. Dashboard → Player: pause/skip/volume reflect instantly in chat state and vice versa.
7. Restart the container (`docker compose restart`) — queue, position and identity survive.

The native voice path (handshake + OpusMusic streaming) is implemented in
`sidecar/` on top of tsclientlib. It is compile- and IPC-verified and
protocol-complete, but live-tested only against real servers by you —
if audio doesn't reach the channel, check `docs/TROUBLESHOOTING.md` §1
first and report findings in a GitHub issue.

## Upgrades

Replace the image and keep the `cadence-data` volume — settings, identity,
playlists, history and users survive updates:
`docker compose pull && docker compose up -d --build`.
