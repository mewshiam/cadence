import { DatabaseSync } from 'node:sqlite';
import { mkdirSync } from 'node:fs';
import { join } from 'node:path';

/** Migrations run transactionally, in order, exactly once. */
const MIGRATIONS: string[] = [
	// v1 — initial schema
	`
	CREATE TABLE users (
		id INTEGER PRIMARY KEY AUTOINCREMENT,
		username TEXT NOT NULL UNIQUE COLLATE NOCASE,
		password_hash TEXT NOT NULL,
		role TEXT NOT NULL DEFAULT 'listener',
		custom_permissions TEXT,
		enabled INTEGER NOT NULL DEFAULT 1,
		created_at INTEGER NOT NULL,
		last_login_at INTEGER
	);
	CREATE TABLE web_sessions (
		token_hash TEXT PRIMARY KEY,
		user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
		created_at INTEGER NOT NULL,
		expires_at INTEGER NOT NULL,
		last_used_at INTEGER,
		ip TEXT
	);
	CREATE TABLE ts3_uid_map (
		uid TEXT PRIMARY KEY,
		role TEXT,
		display_name TEXT,
		custom_permissions TEXT,
		updated_at INTEGER NOT NULL
	);
	CREATE TABLE server_group_map (
		group_id INTEGER PRIMARY KEY,
		role TEXT NOT NULL,
		updated_at INTEGER NOT NULL
	);
	CREATE TABLE custom_roles (
		id TEXT PRIMARY KEY,
		name TEXT NOT NULL,
		permissions TEXT NOT NULL
	);
	CREATE TABLE playlists (
		id INTEGER PRIMARY KEY AUTOINCREMENT,
		name TEXT NOT NULL,
		owner_uid TEXT,
		owner_user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
		created_at INTEGER NOT NULL,
		updated_at INTEGER NOT NULL
	);
	CREATE TABLE playlist_items (
		id INTEGER PRIMARY KEY AUTOINCREMENT,
		playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
		position INTEGER NOT NULL,
		title TEXT NOT NULL,
		artist TEXT,
		provider TEXT NOT NULL,
		original_url TEXT NOT NULL,
		duration_sec REAL,
		thumbnail_url TEXT,
		added_at INTEGER NOT NULL,
		added_by TEXT
	);
	CREATE INDEX idx_playlist_items ON playlist_items(playlist_id, position);
	CREATE TABLE history (
		id INTEGER PRIMARY KEY AUTOINCREMENT,
		title TEXT NOT NULL,
		artist TEXT,
		provider TEXT NOT NULL,
		original_url TEXT NOT NULL,
		thumbnail_url TEXT,
		played_at INTEGER NOT NULL,
		duration_sec REAL,
		listeners INTEGER,
		added_by TEXT
	);
	CREATE INDEX idx_history_played ON history(played_at DESC);
	CREATE TABLE radio_stations (
		id INTEGER PRIMARY KEY AUTOINCREMENT,
		name TEXT NOT NULL,
		url TEXT NOT NULL,
		homepage TEXT,
		genre TEXT,
		sort_order INTEGER NOT NULL DEFAULT 0,
		enabled INTEGER NOT NULL DEFAULT 1
	);
	CREATE TABLE queue_items (
		id TEXT PRIMARY KEY,
		position INTEGER NOT NULL,
		title TEXT NOT NULL,
		artist TEXT,
		provider TEXT NOT NULL,
		provider_track_id TEXT,
		original_url TEXT NOT NULL,
		thumbnail_url TEXT,
		duration_sec REAL,
		is_live INTEGER NOT NULL DEFAULT 0,
		added_at INTEGER NOT NULL,
		added_by_name TEXT,
		added_by_uid TEXT,
		added_by_origin TEXT
	);
	CREATE INDEX idx_queue_position ON queue_items(position);
	CREATE TABLE state_snapshot (
		id INTEGER PRIMARY KEY CHECK (id = 1),
		data TEXT NOT NULL,
		updated_at INTEGER NOT NULL
	);
	CREATE TABLE proxy_state (
		id INTEGER PRIMARY KEY CHECK (id = 1),
		last_success_at INTEGER,
		last_error TEXT,
		last_error_at INTEGER
	);
	CREATE TABLE settings (
		key TEXT PRIMARY KEY,
		value TEXT NOT NULL,
		updated_at INTEGER NOT NULL
	);
	`,
];

export class Db {
	private db: DatabaseSync;

	constructor(dataDir: string, filename = 'cadence.db') {
		mkdirSync(dataDir, { recursive: true });
		this.db = new DatabaseSync(join(dataDir, filename));
		this.db.exec('PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;');
		this.migrate();
	}

	private migrate(): void {
		this.db.exec('CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL)');
		let current = 0;
		const row = this.db.prepare('SELECT version FROM schema_version').get() as { version: number } | undefined;
		if (row) current = row.version;
		for (let v = current; v < MIGRATIONS.length; v += 1) {
			const sql = MIGRATIONS[v];
			if (!sql) break;
			this.db.exec('BEGIN');
			try {
				this.db.exec(sql);
				if (current === 0) {
					this.db.exec('DELETE FROM schema_version');
					this.db.prepare('INSERT INTO schema_version (version) VALUES (?)').run(v + 1);
				} else {
					this.db.prepare('UPDATE schema_version SET version = ?').run(v + 1);
				}
				this.db.exec('COMMIT');
			} catch (err) {
				this.db.exec('ROLLBACK');
				throw new Error(`Migration ${v + 1} failed: ${String(err)}`);
			}
		}
	}

	prepare(sql: string) {
		return this.db.prepare(sql);
	}

	exec(sql: string): void {
		this.db.exec(sql);
	}

	/** Run a function inside a transaction. */
	tx<T>(fn: () => T): T {
		this.db.exec('BEGIN');
		try {
			const result = fn();
			this.db.exec('COMMIT');
			return result;
		} catch (err) {
			this.db.exec('ROLLBACK');
			throw err;
		}
	}

	/** Consistent online backup (used by the backup exporter). */
	backupTo(path: string): void {
		this.db.prepare('VACUUM INTO ?').run(path);
	}

	close(): void {
		this.db.close();
	}
}
