/**
 * Cadence bot — composition root. Wires storage, configuration, the
 * proxy-aware media engine, the TeamSpeak sidecar, playback, chat commands
 * and the web server into one process (docs/ARCHITECTURE.md §3).
 */
import { existsSync, mkdirSync, readFileSync, writeFileSync, rmSync, readdirSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { randomBytes } from 'node:crypto';
import { logger } from '@cadence/core';
import { Db, EventBus, UserStore, LibraryStore, RuntimeStore, ConfigManager, PermissionManager, hashPassword } from '@cadence/core';
import { createMediaEngine, ProxyManager, AudioPipeline } from '@cadence/media';
import { Ts3Connection, ChatCommandHandler } from '@cadence/ts3';
import { QueueManager, PlaybackController } from '@cadence/playback';
import { createWebServer } from '@cadence/server';
import { RealtimeHub } from '@cadence/server';
import type { AudioInput } from '@cadence/media';
import { APP_NAME, APP_VERSION } from '@cadence/shared';

// ---- bootstrap environment -------------------------------------------------

try {
	process.loadEnvFile();
} catch {
	/* .env is optional */
}

const DATA_DIR = process.env.CADENCE_DATA_DIR ?? './data';
const LISTEN_HOST = process.env.CADENCE_LISTEN_HOST ?? '0.0.0.0';
const LISTEN_PORT = Number(process.env.CADENCE_LISTEN_PORT ?? 8080);
const SIDECAR_BIN =
	process.env.CADENCE_SIDECAR_BIN ??
	['./sidecar/target/release/cadence-ts3', './sidecar/target/debug/cadence-ts3'].find((p) => existsSync(p)) ??
	'cadence-ts3';
const YTDLP_PATH = process.env.CADENCE_YTDLP_PATH ?? 'yt-dlp';
const FFMPEG_PATH = process.env.CADENCE_FFMPEG_PATH ?? 'ffmpeg';
const DASHBOARD_DIR = process.env.CADENCE_DASHBOARD_DIR ?? new URL('../../dashboard/dist', import.meta.url).pathname;

mkdirSync(DATA_DIR, { recursive: true });
mkdirSync(join(DATA_DIR, 'logs'), { recursive: true });
mkdirSync(join(DATA_DIR, 'cache'), { recursive: true });

// ---- core services -----------------------------------------------------------

const events = new EventBus();
const log = logger.component('bot');
log.info(`${APP_NAME} v${APP_VERSION} starting (node ${process.version})`);

const db = new Db(DATA_DIR);
const users = new UserStore(db);
const library = new LibraryStore(db);
const runtime = new RuntimeStore(db);
const config = new ConfigManager(runtime, events);
logger.setLevel(config.get().advanced.logLevel);
if (config.get().advanced.logFile) {
	logger.setFile(join(DATA_DIR, 'logs', 'cadence.log'));
}
const permissions = new PermissionManager(users, config);

// The media proxy: ALL music traffic flows through it; TeamSpeak never does.
const proxy = new ProxyManager(
	config,
	events,
	(patch) => runtime.saveProxyState(patch),
	runtime.loadProxyState(),
);
const media = createMediaEngine({
	config,
	proxy,
	ytdlpPath: YTDLP_PATH,
	ytdlpCacheDir: join(DATA_DIR, 'cache', 'ytdlp'),
});

// ---- TeamSpeak ---------------------------------------------------------------

const connection = new Ts3Connection({ config, events, binaryPath: SIDECAR_BIN });

// Identity persistence: reuse a stored identity, persist generated ones.
const IDENTITY_PATH = join(DATA_DIR, 'identity.txt');
events.on('ts3:identity', (identity) => {
	const id = String(identity);
	writeFileSync(IDENTITY_PATH, `${id}\n`, { mode: 0o600 });
	log.info('New TeamSpeak identity generated and stored');
});

// ---- playback ------------------------------------------------------------------

const queue = new QueueManager(config, events, runtime);

function createPipeline(input: AudioInput, gain: number): AudioPipeline {
	const audio = config.get().audio;
	return new AudioPipeline(input, {
		ffmpegPath: FFMPEG_PATH,
		sampleRate: audio.sampleRate,
		channels: audio.channels === 'stereo' ? 2 : 1,
		loudnessNormalization: audio.loudnessNormalization,
		loudnessTargetLUFS: audio.loudnessTargetLUFS,
		proxy,
		gain,
	});
}

const playback = new PlaybackController({
	config,
	events,
	library,
	runtime,
	resolver: media.resolver,
	queue,
	sink: connection.asAudioSink(),
	getListeners: () => connection.listeners(),
	announce: (text) => connection.sendChannelText(text),
	createPipeline: (input, gain) => createPipeline(input, gain),
});

const commands = new ChatCommandHandler({
	connection,
	playback,
	queue,
	library,
	resolver: media.resolver,
	permissions,
	users,
	config,
	events,
});
events.on('ts3:textMessage', (msg) => {
	try {
		commands.handleMessage(msg as Parameters<typeof commands.handleMessage>[0]);
	} catch (err) {
		log.error(`Command dispatch failed: ${err instanceof Error ? err.message : String(err)}`);
	}
});

// ---- first-boot admin account ------------------------------------------------

function bootstrapAdmin(): void {
	if (users.count() > 0) return;
	const envPassword = process.env.CADENCE_INITIAL_ADMIN_PASSWORD;
	const password = envPassword && envPassword.length >= 8 ? envPassword : randomBytes(12).toString('base64url');
	users.create('admin', hashPassword(password), 'admin');
	const hintPath = join(DATA_DIR, 'initial-admin-password.txt');
	if (!envPassword) {
		writeFileSync(hintPath, `admin / ${password}\n(This file was created on first boot — delete it after saving the password.)\n`, { mode: 0o600 });
		log.warn(`First boot: created admin user. Password: ${password}`);
		log.warn(`Also written to ${hintPath}`);
	} else {
		log.info('First boot: created admin user from CADENCE_INITIAL_ADMIN_PASSWORD.');
	}
}

bootstrapAdmin();

// ---- temp file cleanup ---------------------------------------------------------

function cleanupTempFiles(): void {
	if (!config.get().automation.cleanupTempFiles) return;
	const cacheDir = join(DATA_DIR, 'cache');
	const maxAgeMs = 24 * 3600 * 1000;
	try {
		for (const entry of readdirSync(cacheDir, { withFileTypes: true })) {
			const path = join(cacheDir, entry.name);
			try {
				if (entry.isDirectory()) continue; // yt-dlp cache manages itself
				if (Date.now() - statSync(path).mtimeMs > maxAgeMs) {
					rmSync(path);
				}
			} catch {
				/* skip */
			}
		}
	} catch {
		/* ignore */
	}
}
cleanupTempFiles();
const cleanupTimer = setInterval(cleanupTempFiles, 3600_000);

// ---- start everything ------------------------------------------------------------

async function main() {
	await connection.start();
	playback.startSnapshots();
	playback.restoreFromSnapshot();

	const hub = new RealtimeHub({ events, connection, playback, queue, library, proxy });
	const app = await createWebServer(
		{
			events,
			connection,
			playback,
			queue,
			library,
			proxy,
			db,
			users,
			runtime,
			permissions,
			config,
			resolver: media.resolver,
			logger,
			dataDir: DATA_DIR,
			hub,
		},
		{ host: LISTEN_HOST, port: LISTEN_PORT, dashboardDir: DASHBOARD_DIR },
	);
	log.info(`Dashboard listening on http://${LISTEN_HOST}:${LISTEN_PORT}`);

	const shutdown = async (signal: string) => {
		log.info(`Received ${signal} — shutting down`);
		clearInterval(cleanupTimer);
		playback.stopTimers();
		playback.saveSnapshot();
		try {
			await connection.stop();
		} catch {
			/* ignore */
		}
		try {
			await app.close();
		} catch {
			/* ignore */
		}
		db.close();
		logger.close();
		process.exit(0);
	};
	process.on('SIGINT', () => void shutdown('SIGINT'));
	process.on('SIGTERM', () => void shutdown('SIGTERM'));
}

main().catch((err) => {
	log.error(`Fatal: ${err instanceof Error ? err.stack : String(err)}`);
	process.exit(1);
});
