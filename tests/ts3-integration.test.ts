import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Db, EventBus, ConfigManager, RuntimeStore, PermissionManager, UserStore, LibraryStore } from '@cadence/core';
import { ProxyManager } from '../packages/media/src/proxy.js';
import { QueueManager } from '@cadence/playback';
import { PlaybackController } from '../packages/playback/src/playback.js';
import { Ts3Connection } from '../packages/ts3/src/connection.js';
import { ChatCommandHandler } from '../packages/ts3/src/commands.js';
import type { ResolvedTrack } from '@cadence/shared';

const FFMPEG = execFileSync('bash', ['-c', 'command -v ffmpeg || echo ffmpeg']).toString().trim();

let tmpDir: string;
beforeAll(() => {
	tmpDir = mkdtempSync(join(tmpdir(), 'cadence-fake-'));
});
afterAll(() => rmSync(tmpDir, { recursive: true, force: true }));

function makeEnv() {
	const db = new Db(tmpDir, `ts3-${Date.now()}-${Math.random().toString(36).slice(2)}.db`);
	const events = new EventBus();
	const store = new RuntimeStore(db);
	const users = new UserStore(db);
	const library = new LibraryStore(db);
	const config = new ConfigManager(store, events, {});
	config.setValues('teamspeak', { host: 'fake.local', port: 9987 });
	config.setValues('automation', { pauseWhenAlone: false });
	const proxy = new ProxyManager(config, events, (p) => store.saveProxyState(p), store.loadProxyState());
	const queue = new QueueManager(config, events, store);
	const connection = new Ts3Connection({
		config,
		events,
		binaryPath: process.execPath,
		sidecarArgs: [join(import.meta.dirname, 'fixtures/fake-sidecar.mjs')],
	});
	return { db, events, store, users, library, config, proxy, queue, connection };
}

/** A sink that records PCM and answers buffer levels. */
function recordingSink() {
	let bytes = 0;
	return {
		started: false,
		stopped: false,
		startAudio() {
			this.started = true;
		},
		stopAudio() {
			this.stopped = true;
		},
		writePcm(chunk: Buffer) {
			bytes += chunk.length;
			return true;
		},
		onBufferLevel(cb: (ms: number, high: boolean) => void) {
			cb(0, false);
		},
		get bytes() {
			return bytes;
		},
	};
}

describe('fake-sidecar integration: TS3 connection', () => {
	it('connects through the sidecar, tracks state and clients', async () => {
		const ctx = makeEnv();
		await ctx.connection.start();
		// The fake connects immediately; wait for state propagation.
		await new Promise((r) => setTimeout(r, 500));
		expect(ctx.connection.state.connected).toBe(true);
		expect(ctx.connection.state.serverName).toBe('Fake Server');
		expect(ctx.connection.state.channel?.name).toBe('Default Channel');
		expect(ctx.connection.listeners().length).toBe(2);
		expect(ctx.connection.client?.getProxyEnvVars()).toEqual([]);
		// Follow-user move.
		await ctx.connection.moveToChannel(42);
		await new Promise((r) => setTimeout(r, 300));
		expect(ctx.connection.state.channel?.id).toBe(42);
		await ctx.connection.stop();
		ctx.db.close();
	});

	it('forwards chat messages to the command handler and replies in channel', async () => {
		const ctx = makeEnv();
		const sink = recordingSink();
		const playback = new PlaybackController({
			config: ctx.config,
			events: ctx.events,
			library: ctx.library,
			runtime: ctx.store,
			resolver: null as never,
			queue: ctx.queue,
			sink,
			getListeners: () => ctx.connection.listeners(),
			announce: () => {},
			createPipeline: () => null as never,
		});
		const commands = new ChatCommandHandler({
			connection: ctx.connection,
			playback,
			queue: ctx.queue,
			library: ctx.library,
			resolver: null as never,
			permissions: new PermissionManager(ctx.users, ctx.config),
			users: ctx.users,
			config: ctx.config,
			events: ctx.events,
		});
		await ctx.connection.start();
		await new Promise((r) => setTimeout(r, 500));

		const replies: string[] = [];
		ctx.connection.sendChannelText = (text: string) => replies.push(text);
		ctx.events.on('ts3:textMessage', (msg: unknown) => {
			commands.handleMessage(msg as never);
		});
		// Alice (uid user1) sends !ping.
		ctx.events.emit('ts3:textMessage', {
			from: { clientId: 3, uid: 'user1', nickname: 'Alice' },
			targetMode: 'channel',
			text: '!ping',
		});
		await new Promise((r) => setTimeout(r, 400));
		expect(replies.some((t) => t.includes('Pong'))).toBe(true);
		// Unknown command is ignored silently.
		replies.length = 0;
		ctx.events.emit('ts3:textMessage', { from: { clientId: 3, uid: 'user1', nickname: 'Alice' }, targetMode: 'channel', text: 'hello world' });
		await new Promise((r) => setTimeout(r, 200));
		expect(replies.length).toBe(0);
		// Listeners without permission are denied: !clear for a listener.
		ctx.events.emit('ts3:textMessage', { from: { clientId: 3, uid: 'nobody', nickname: 'Guest' }, targetMode: 'channel', text: '!clear' });
		await new Promise((r) => setTimeout(r, 300));
		expect(replies.some((t) => t.includes("don't have permission"))).toBe(true);
		await ctx.connection.stop();
		ctx.db.close();
	});
});

describe('fake-sidecar integration: audio pipeline', () => {
	it('decodes a generated WAV to PCM and forwards it to the sink', async () => {
		const ctx = makeEnv();
		await ctx.connection.start();
		await new Promise((r) => setTimeout(r, 300));
		const sink = recordingSink();

		// Generate a 2-second sine wave as a WAV file.
		const wav = join(tmpDir, 'sine.wav');
		execFileSync(FFMPEG, ['-f', 'lavfi', '-i', 'sine=frequency=440:duration=2', '-ar', '48000', '-ac', '2', wav]);

		const { AudioPipeline } = await import('../packages/media/src/ffmpeg.js');
		const pipeline = new AudioPipeline(
			{ filePath: wav },
			{
				ffmpegPath: FFMPEG,
				sampleRate: 48000,
				channels: 2,
				loudnessNormalization: false,
				loudnessTargetLUFS: -16,
				proxy: ctx.proxy,
				gain: 1,
			},
		);
		sink.startAudio();
		pipeline.on('data', (chunk: Buffer) => sink.writePcm(chunk));
		await pipeline.start();
		await new Promise<void>((resolve) => pipeline.on('end', () => resolve()));
		// 2 s of 48 kHz stereo s16 = 192000 * 2 bytes.
		expect(sink.bytes).toBeGreaterThan(300_000);
		expect(sink.bytes).toBeLessThan(400_000);
		// Gain scaling multiplies samples.
		const { applyGain } = await import('../packages/media/src/ffmpeg.js');
		const loud = applyGain(Buffer.from([0x10, 0x00, 0xf0, 0x00]), 2);
		expect(loud.readInt16LE(0)).toBe(0x20);
		await ctx.connection.stop();
		ctx.db.close();
	});
});
