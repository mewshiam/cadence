import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { EventEmitter } from 'node:events';
import { IPC_FRAME_CONTROL, IPC_FRAME_PCM } from '@cadence/shared';
import type { SidecarCommand, SidecarEvent } from '@cadence/shared';
import { logger } from '@cadence/core';

const READY_TIMEOUT_MS = 20_000;
const HEALTH_INTERVAL_MS = 10_000;
const HEALTH_TIMEOUT_MS = 30_000;
const BACKOFF_MIN_MS = 500;
const BACKOFF_MAX_MS = 30_000;
const BACKOFF_RESET_MS = 5 * 60_000;

/**
 * Owns the Rust sidecar process lifecycle and the binary IPC protocol
 * (docs/ARCHITECTURE.md §5.2). The sidecar is spawned with a sanitized
 * environment: no proxy variables exist inside it, ever.
 */
export class SidecarClient extends EventEmitter {
	private proc: ChildProcessWithoutNullStreams | null = null;
	private stdoutBuf = '';
	private stderrBuf = '';
	private exiting = false;
	private restarts = 0;
	private lastStableAt = 0;
	private lastPingNonce = 0;
	private lastPongAt = 0;
	private healthTimer: NodeJS.Timeout | null = null;
	private restartTimer: NodeJS.Timeout | null = null;
	private _ready = false;

	constructor(
		private binaryPath: string,
		private args: string[] = [],
	) {
		super();
	}

	get ready(): boolean {
		return this._ready;
	}

	get restartCount(): number {
		return this.restarts;
	}

	/**
	 * Network isolation proof: read the sidecar's environment and report any
	 * proxy variables found (there must be none). Returns null when the
	 * process is not running.
	 */
	getProxyEnvVars(): string[] | null {
		const pid = this.proc?.pid;
		if (!pid) return null;
		try {
			const env = readFileSync(`/proc/${pid}/environ`, 'utf8');
			return env
				.split('\0')
				.filter((entry) => /^(http_proxy|https_proxy|all_proxy|no_proxy|ftp_proxy)=/i.test(entry))
				.map((entry) => entry.split('=')[0]!);
		} catch {
			return null;
		}
	}

	get pid(): number | null {
		return this.proc?.pid ?? null;
	}

	/**
	 * Start the sidecar. Resolves on the first `ready` event. Resolves
	 * immediately (without spawning) when the binary does not exist only if
	 * `allowMissing` — used by tests/dev without the sidecar.
	 */
	async start(allowMissing = false): Promise<void> {
		if (this._ready) return;
		await this.spawnProcess();
		if (allowMissing && !this.proc) return;
		await new Promise<void>((resolve, reject) => {
			const timer = setTimeout(() => {
				reject(new Error('Sidecar did not become ready in time'));
				this.kill();
			}, READY_TIMEOUT_MS);
			this.once('event:ready', () => {
				clearTimeout(timer);
				resolve();
			});
			this.once('dead', () => {
				clearTimeout(timer);
				reject(new Error('Sidecar exited before becoming ready'));
			});
		});
	}

	private async spawnProcess(): Promise<void> {
		if (this.exiting) return;
		if (this.restartTimer) {
			clearTimeout(this.restartTimer);
			this.restartTimer = null;
		}
		if (this.lastStableAt && Date.now() - this.lastStableAt > BACKOFF_RESET_MS && this.restarts > 0) {
			this.restarts = 0;
		}
		// Sanitized environment: the TeamSpeak plane must never see proxy
		// settings, whatever the host or the app process inherited.
		const env: Record<string, string> = {};
		for (const [k, v] of Object.entries(process.env)) {
			if (v === undefined) continue;
			if (/^(http_proxy|https_proxy|all_proxy|no_proxy|ftp_proxy)$/i.test(k)) continue;
			env[k] = v;
		}
		this.proc = spawn(this.binaryPath, this.args, {
			env,
			stdio: ['pipe', 'pipe', 'pipe'],
		});
		this.stdoutBuf = '';
		this.stderrBuf = '';
		this.proc.stdout.setEncoding('utf8');
		this.proc.stdout.on('data', (chunk: string) => this.onStdout(chunk));
		this.proc.stderr.setEncoding('utf8');
		this.proc.stderr.on('data', (chunk: string) => this.onStderr(chunk));
		this.proc.on('error', (err) => {
			logger.component('sidecar').error(`Failed to start sidecar: ${err.message}`);
			this.handleExit(-1);
		});
		this.proc.on('exit', (code, signal) => this.handleExit(code ?? -1, signal ?? ''));
	}

	private handleExit(code: number, signal?: string): void {
		const wasReady = this._ready;
		this._ready = false;
		this.stopHealth();
		if (this.exiting) {
			this.emit('dead', { intentional: true });
			return;
		}
		if (wasReady) this.lastStableAt = Date.now();
		this.restarts += 1;
		const delay = Math.min(BACKOFF_MAX_MS, BACKOFF_MIN_MS * 2 ** Math.min(this.restarts, 6));
		logger.component('sidecar').warn(`Sidecar exited (${signal || `code ${code}`}), restarting in ${delay} ms (restart #${this.restarts})`);
		this.emit('restarting', { attempt: this.restarts, delay });
		this.restartTimer = setTimeout(() => {
			this.spawnProcess().catch((err) => logger.component('sidecar').error(`Spawn failed: ${String(err)}`));
		}, delay);
	}

	private onStdout(chunk: string): void {
		this.stdoutBuf += chunk;
		let nl: number;
		while ((nl = this.stdoutBuf.indexOf('\n')) >= 0) {
			const line = this.stdoutBuf.slice(0, nl).trim();
			this.stdoutBuf = this.stdoutBuf.slice(nl + 1);
			if (!line) continue;
			let event: SidecarEvent;
			try {
				event = JSON.parse(line) as SidecarEvent;
			} catch {
				logger.component('sidecar').error(`Unparseable sidecar output: ${line.slice(0, 200)}`);
				continue;
			}
			this.handleEvent(event);
		}
	}

	private handleEvent(event: SidecarEvent): void {
		switch (event.t) {
			case 'ready':
				this._ready = true;
				this.startHealth();
				this.emit('event:ready', event);
				break;
			case 'pong':
				this.lastPongAt = Date.now();
				break;
			case 'audioStopped':
				this.emit('event', event);
				break;
			default:
				this.emit('event', event);
		}
		this.emit(`event:${event.t}`, event);
	}

	private onStderr(chunk: string): void {
		// Structured log lines from the sidecar (tracing output).
		this.stderrBuf += chunk;
		let nl: number;
		while ((nl = this.stderrBuf.indexOf('\n')) >= 0) {
			const line = this.stderrBuf.slice(0, nl).trim();
			this.stderrBuf = this.stderrBuf.slice(nl + 1);
			if (!line) continue;
			// tracing lines: "LEVEL message" — map roughly to our levels.
			const level = line.slice(0, 5).toUpperCase();
			if (level.startsWith('ERROR')) logger.component('sidecar').error(line);
			else if (level.startsWith('WARN')) logger.component('sidecar').warn(line);
			else logger.component('sidecar').debug(line);
		}
	}

	// ---- outgoing ---------------------------------------------------------

	sendCommand(cmd: SidecarCommand): void {
		const payload = Buffer.from(JSON.stringify(cmd), 'utf8');
		const header = Buffer.alloc(5);
		header.writeUInt8(IPC_FRAME_CONTROL, 0);
		header.writeUInt32BE(payload.length, 1);
		this.writeRaw(Buffer.concat([header, payload]));
	}

	/** Send PCM audio (any chunk size; the sidecar re-frames). */
	writePcm(chunk: Buffer): boolean {
		if (!this._ready || this.exiting) return false;
		const header = Buffer.alloc(5);
		header.writeUInt8(IPC_FRAME_PCM, 0);
		header.writeUInt32BE(chunk.length, 1);
		return this.writeRaw(Buffer.concat([header, chunk]));
	}

	private writeRaw(buf: Buffer): boolean {
		if (!this.proc?.stdin.writable) return false;
		return this.proc.stdin.write(buf);
	}

	// ---- health ------------------------------------------------------------

	private startHealth(): void {
		this.stopHealth();
		this.lastPongAt = Date.now();
		this.healthTimer = setInterval(() => {
			if (!this._ready) return;
			if (Date.now() - this.lastPongAt > HEALTH_TIMEOUT_MS) {
				logger.component('sidecar').error('Sidecar health check failed — killing for restart');
				this.kill();
				return;
			}
			this.lastPingNonce = (this.lastPingNonce + 1) % 1_000_000;
			this.sendCommand({ t: 'ping', nonce: this.lastPingNonce });
		}, HEALTH_INTERVAL_MS);
	}

	private stopHealth(): void {
		if (this.healthTimer) {
			clearInterval(this.healthTimer);
			this.healthTimer = null;
		}
	}

	/** Hard stop (restart) — used by the supervisor and health checks. */
	kill(): void {
		this.proc?.kill('SIGKILL');
	}

	stop(): void {
		this.exiting = true;
		this.stopHealth();
		if (this.restartTimer) clearTimeout(this.restartTimer);
		try {
			this.proc?.stdin.end();
		} catch {
			/* ignore */
		}
		this.proc?.kill('SIGTERM');
	}
}
