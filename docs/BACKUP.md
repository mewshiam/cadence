# Backup & restore

## Quick backup (dashboard)

**Backup page → Download backup** produces a portable JSON bundle with:
settings, the TeamSpeak identity, users (without passwords), TS3 mappings,
custom roles, playlists, radio stations and recent history.

## Restore

**Backup page → Choose backup file**. Behavior: settings, mappings and roles
are replaced; playlists/stations are appended; restored user accounts get a
placeholder password you must reset. All issues are reported on-screen.

## Full / byte-exact backup (recommended for migrations)

Everything lives in the data volume (`/data` inside the container, `./data`
for source installs):

```
docker compose stop cadence
docker run --rm -v cadence_cadence-data:/data -v $PWD:/backup alpine \
  tar czf /backup/cadence-data-backup.tar.gz -C /data .
docker compose start cadence
```

Restore is the reverse (stop → replace volume contents → start). The volume
contains:

| File | Purpose |
| --- | --- |
| `cadence.db` | SQLite: settings, users, sessions, playlists, history, radio, queue snapshots |
| `identity.txt` | TeamSpeak identity (the bot's permanent fingerprint — treat as a secret) |
| `logs/` | Rolling application logs |
| `cache/` | yt-dlp cache (safe to delete) |
| `initial-admin-password.txt` | First-boot hint (delete after use) |

## What survives updates

The compose volume persists across image upgrades, so the bot keeps its
identity (same unique TS3 id), settings, playlists and history. Database
migrations run automatically at startup.

## Scheduled backups (example cron on the host)

```
15 4 * * * cd /path/to/cadence && docker compose stop cadence && docker run --rm -v cadence_cadence-data:/data -v /backups:/backup alpine tar czf /backup/cadence-$(date +\%F).tar.gz -C /data . && docker compose start cadence
```
