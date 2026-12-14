# Troubleshooting

## 1. Bot connects but plays no audio

- Check **Proxy & Network → diagnostics** if a proxy is configured — a dead
  proxy stops all media (by design).
- Dashboard → Logs, filter `ffmpeg`/`media`: `FFmpeg failed (exit …)` means
  the source URL couldn't be decoded. Retry, or try another provider.
- Sidecar log lines (`sidecar` component) show TS3-side send errors.
- A "Sending audio while muted" sidecar warning means output-muted in TS3 UI.
- Still nothing? Enable Settings → Advanced → log level `debug`, reproduce,
  and include the log excerpt in a bug report.

## 2. Bot doesn't join the server

- Settings → TeamSpeak Connection: bare host (no `ts3server://` scheme), voice
  port (9987 by default, *not* the ServerQuery port).
- Server password needed? Channel path exact? Check the `ts3` log component.
- If the server requires a higher identity security level, the sidecar raises
  its identity to level 8; some servers demand more (contact the admin or use
  the TS3 client to raise your identity, then import it in Settings → Bot
  Identity).
- Kicked repeatedly? Enable "Recover after kick/move" (default on).

## 3. Media fails only through the proxy

`PROXY_UNAVAILABLE` → proxy down/wrong host. **In Docker `127.0.0.1` is the
container itself** — use `host.docker.internal` and see docs/PROXY.md.
`PROXY_AUTH_FAILED` → wrong credentials. `GEO_BLOCKED` / `AUTH_REQUIRED`
(from yt-dlp) → pick a different exit node; YouTube often challenges
datacenter IPs regardless of Cadence.

## 4. YouTube: "Sign in to confirm you're not a bot"

YouTube actively blocks datacenter IPs. Options: route the proxy through a
residential exit; keep yt-dlp updated (the image installs the latest release
at build time — rebuild the image); prefer SoundCloud/direct links meanwhile.

## 5. Fallback substitutes the wrong track

The engine only substitutes when the title similarity alone is ≥ 0.5 and the
combined confidence ≥ 0.75 (tunable in Settings → Music Providers). Lower
the auto-play threshold or raise it — or disable fallback and use
`!search` + `!pick`.

## 6. Dashboard shows "reconnecting"

The WebSocket dropped. It auto-reconnects (badge turns green). If `/api/health`
also fails, check the container (`docker compose ps`, `docker compose logs cadence`).

## 7. Login lost / admin password reset

Stop the container, delete `data/initial-admin-password.txt` *won't* help
after setup — instead reset via SQLite: delete the row from `web_sessions` and
`UPDATE users SET password_hash='…'` using the scrypt format from
`packages/core/src/passwords.ts`, or simply recreate the data volume (fresh
install, identity will be regenerated).

## 8. High CPU / memory

Settings → Audio: disable loudness normalization (it costs one extra pass),
lower the bitrate, reduce the jitter buffer. Loudness normalization is the
main CPU knob. `stats.view` (dashboard) shows per-subsystem counters.

## 9. Restarts / crashes

The container restarts automatically (`unless-stopped`); the sidecar process
is additionally supervised by the bot with exponential backoff. Sidecar restart
count is visible on the Overview page. Frequent restarts with `panic` in the
`sidecar` log = bug — please report it with logs.
