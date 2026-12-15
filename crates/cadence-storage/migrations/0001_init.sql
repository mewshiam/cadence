-- Cadence initial schema. All timestamps are RFC 3339 strings (UTC).

-- Runtime settings, one JSON object per top-level section of `Settings`.
CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE roles (
    id                   TEXT PRIMARY KEY,
    name                 TEXT NOT NULL,
    description          TEXT NOT NULL DEFAULT '',
    permissions          TEXT NOT NULL,            -- JSON array of permission names
    ts_server_groups     TEXT NOT NULL DEFAULT '[]', -- JSON array of numbers
    ts_unique_ids        TEXT NOT NULL DEFAULT '[]', -- JSON array of strings
    built_in             INTEGER NOT NULL DEFAULT 0,
    default_for_unknown  INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE users (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    username      TEXT NOT NULL UNIQUE COLLATE NOCASE,
    password_hash TEXT NOT NULL,
    role_id       TEXT NOT NULL REFERENCES roles(id),
    enabled       INTEGER NOT NULL DEFAULT 1,
    created_at    TEXT NOT NULL,
    last_login_at TEXT
);

CREATE TABLE sessions (
    token_hash    TEXT PRIMARY KEY,
    user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    csrf_token    TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    last_seen_at  TEXT NOT NULL,
    expires_at    TEXT NOT NULL,
    remote        TEXT NOT NULL DEFAULT ''
);
CREATE INDEX idx_sessions_user ON sessions(user_id);
CREATE INDEX idx_sessions_expiry ON sessions(expires_at);

-- Upcoming tracks. The currently playing track is kept in `meta` (key = now_playing).
CREATE TABLE queue (
    position           INTEGER PRIMARY KEY,
    provider           TEXT NOT NULL,
    track_id           TEXT NOT NULL,
    track_json         TEXT NOT NULL,
    requested_by       TEXT,
    requested_by_name  TEXT,
    added_at           TEXT NOT NULL
);

CREATE TABLE history (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    played_at          TEXT NOT NULL,
    provider           TEXT NOT NULL,
    track_id           TEXT NOT NULL,
    track_json         TEXT NOT NULL,
    requested_by       TEXT,
    requested_by_name  TEXT,
    played_seconds     REAL NOT NULL DEFAULT 0
);
CREATE INDEX idx_history_played ON history(played_at DESC);

CREATE TABLE radio_stations (
    id        TEXT PRIMARY KEY,
    name      TEXT NOT NULL,
    url       TEXT NOT NULL,
    genre     TEXT NOT NULL DEFAULT '',
    notes     TEXT NOT NULL DEFAULT '',
    sort      INTEGER NOT NULL DEFAULT 0,
    added_at  TEXT NOT NULL
);

-- owner NULL = administrator-managed (shared) playlist.
CREATE TABLE playlists (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT NOT NULL,
    owner      TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(name, owner)
);

CREATE TABLE playlist_tracks (
    playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    position    INTEGER NOT NULL,
    track_json  TEXT NOT NULL,
    PRIMARY KEY (playlist_id, position)
);

-- Encrypted blobs (TeamSpeak identity, passwords). Ciphertext format depends on the platform.
CREATE TABLE secrets (
    key   TEXT PRIMARY KEY,
    value BLOB NOT NULL
);

-- Small key/value store for engine state (now_playing, last_shutdown, ...).
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE activity (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    at      TEXT NOT NULL,
    kind    TEXT NOT NULL,
    message TEXT NOT NULL
);
CREATE INDEX idx_activity_at ON activity(at DESC);

CREATE TABLE sound_clips (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    category    TEXT NOT NULL DEFAULT '',
    volume      INTEGER NOT NULL DEFAULT 100,
    file_name   TEXT NOT NULL,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    added_at    TEXT NOT NULL
);
