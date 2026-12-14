# Proxy setup (media traffic)

Cadence strictly separates its network planes:

1. **TeamSpeak plane** — the Rust sidecar opens the UDP/TCP connection to your
   TS3 server directly. There is no proxy code in the sidecar and its process
   environment is sanitized (verified by `tests/` and the dashboard
   diagnostics).
2. **Media plane** — YouTube/SoundCloud/yt-dlp extraction, metadata, artwork,
   audio streams and radio **all** flow through the configured proxy. There is
   no direct-fallback code path: if the proxy is down, media requests fail
   with `PROXY_UNAVAILABLE` while the bot stays connected to TeamSpeak.
3. **Internal plane** — the dashboard/API listen address you configure.

## Configuration

Dashboard → **Proxy & Network** (or `CADENCE_PROXY_*` env). Supports
`socks5h` (SOCKS5, remote DNS — recommended), `socks5` (local DNS),
`http`, `https`; optional username/password (redacted everywhere).
Per-source overrides are supported (e.g. route only yt-dlp through a
different exit). The page includes a live **Test connection** button and
**network isolation diagnostics**.

## Docker: reaching a host proxy

A proxy bound to `127.0.0.1` on the host is **not** reachable from a
container. The compose file maps `host.docker.internal:host-gateway`, so:

- set `CADENCE_PROXY_HOST=host.docker.internal` (default), and
- make your proxy listen on an interface the Docker bridge can reach
  (`0.0.0.0` or the bridge IP) — not loopback.

Verify with:
`docker compose exec cadence node -e "fetch('http://host.docker.internal:10808').then(()=>console.log('reachable'),()=>console.log('NOT reachable'))"`

Alternatives: give the proxy a container of its own (example `gost` service in
`docker-compose.yml`), or run the bot with `network_mode: host`.

## How the separation is enforced

- Node never sets `HTTP(S)_PROXY` process-wide; proxying is explicit per
  request (undici dispatchers; SOCKS via the `socks` package).
- yt-dlp gets an explicit `--proxy` argument derived from the same settings
  (`socks5h://…` keeps DNS remote) and a sanitized environment.
- The sidecar is spawned with `http_proxy/https_proxy/all_proxy/no_proxy`
  stripped — asserted live by `GET /api/diagnostics/network` and by the
  automated network-isolation test suite (`tests/network-isolation.test.ts`:
  media through SOCKS5 in both DNS modes, proxy auth, fail-closed on dead
  proxy, per-source overrides, HTTP-CONNECT tunneling).
