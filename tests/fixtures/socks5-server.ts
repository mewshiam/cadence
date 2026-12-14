import net from 'node:net';

export interface Socks5ServerOptions {
	/** Require username/password auth with these credentials. */
	auth?: { username: string; password: string };
	/** Reject every connection attempt after the greeting (proxy dead-ish). */
	refuseConnect?: boolean;
	/** Destination allowlist; connections to other hosts are refused. */
	allowHosts?: (host: string, port: number) => boolean;
}

/**
 * Minimal RFC-1928 SOCKS5 server for tests. Records every connection
 * attempt (including the *unresolved* hostname, proving remote-DNS
 * behavior) and tunnels to the real destination.
 */
export class Socks5TestServer {
	server: net.Server;
	connections: { host: string; port: number; at: number; user?: string }[] = [];
	port = 0;
	closed = false;

	constructor(private opts: Socks5ServerOptions = {}) {
		this.server = net.createServer((socket) => this.handle(socket));
	}

	async listen(): Promise<number> {
		await new Promise<void>((resolve) => this.server.listen(0, '127.0.0.1', resolve));
		const addr = this.server.address();
		if (addr && typeof addr === 'object') this.port = addr.port;
		return this.port;
	}

	close(): void {
		this.closed = true;
		this.server.close();
	}

	private handle(socket: net.Socket): void {
		let stage: 'greeting' | 'auth' | 'connect' | 'tunnel' = 'greeting';
		let destination: net.Socket | null = null;
		let buffer = Buffer.alloc(0);
		let user: string | undefined;

		const fail = (msg: string) => {
			socket.end();
			socket.destroy();
			destination?.destroy();
			if (msg) throw new Error(msg);
		};

		socket.on('data', (chunk: Buffer) => {
			if (stage === 'tunnel') return; // piping handles everything
			buffer = Buffer.concat([buffer, chunk]);
			try {
				if (stage === 'greeting') {
					// [VER NMETHODS METHODS...]
					if (buffer.length < 2) return;
					const methods = [...buffer.subarray(2, 2 + buffer[1]!)];
					buffer = buffer.subarray(2 + buffer[1]!);
					if (this.opts.auth) {
						if (!methods.includes(0x02)) {
							socket.write(Buffer.from([0x05, 0xff]));
							fail('client refused auth method');
							return;
						}
						stage = 'auth';
						socket.write(Buffer.from([0x05, 0x02]));
					} else {
						stage = 'connect';
						socket.write(Buffer.from([0x05, 0x00]));
					}
				}
				if (stage === 'auth') {
					// [VER ULEN USER PLEN PASS]
					if (buffer.length < 2) return;
					const ulen = buffer[1]!;
					if (buffer.length < 2 + ulen + 1) return;
					const username = buffer.subarray(2, 2 + ulen).toString('utf8');
					const plenOff = 2 + ulen;
					const plen = buffer[plenOff]!;
					if (buffer.length < plenOff + 1 + plen) return;
					const password = buffer.subarray(plenOff + 1, plenOff + 1 + plen).toString('utf8');
					buffer = buffer.subarray(plenOff + 1 + plen);
					const expected = this.opts.auth;
					if (!expected || username !== expected.username || password !== expected.password) {
						socket.write(Buffer.from([0x01, 0x01]));
						fail('auth failed');
						return;
					}
					user = username;
					socket.write(Buffer.from([0x01, 0x00]));
					stage = 'connect';
				}
				if (stage === 'connect' && buffer.length >= 6) {
					// [VER CMD RSV ATYP ADDR... PORT...]
					if (buffer[0] !== 0x05 || buffer[1] !== 0x01) {
						fail(`unexpected socks command ${buffer[1]}`);
						return;
					}
					const atyp = buffer[3]!;
					let host = '';
					let offset = 4;
					if (atyp === 0x01) {
						host = `${buffer[4]}.${buffer[5]}.${buffer[6]}.${buffer[7]}`;
						offset = 8;
					} else if (atyp === 0x03) {
						const len = buffer[4]!;
						host = buffer.subarray(5, 5 + len).toString('utf8');
						offset = 5 + len;
					} else if (atyp === 0x04) {
						const parts: string[] = [];
						for (let i = 0; i < 16; i += 2) parts.push(buffer.subarray(4 + i, 6 + i).toString('hex'));
						host = parts.join(':');
						offset = 20;
					} else {
						fail(`bad atyp ${atyp}`);
						return;
					}
					if (buffer.length < offset + 2) return;
					const port = buffer.readUInt16BE(offset);
					buffer = buffer.subarray(offset + 2);
					this.connections.push({ host, port, at: Date.now(), user });
					if (this.opts.refuseConnect || (this.opts.allowHosts && !this.opts.allowHosts(host, port))) {
						// [VER REP RSV ATYP BND.ADDR BND.PORT] with REP=2 not allowed
						socket.write(Buffer.from([0x05, 0x02, 0x00, 0x01, 0, 0, 0, 0, 0, 0]));
						fail('');
						return;
					}
					const upstream = net.connect({ host, port }, () => {
						socket.write(Buffer.from([0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0]));
						destination = upstream;
						stage = 'tunnel';
						upstream.pipe(socket);
						socket.pipe(upstream);
						// Anything already buffered after the handshake.
						if (buffer.length > 0) upstream.write(buffer);
					});
					upstream.on('error', () => {
						socket.write(Buffer.from([0x05, 0x04, 0x00, 0x01, 0, 0, 0, 0, 0, 0]));
						socket.end();
						socket.destroy();
					});
					socket.on('close', () => upstream.destroy());
					socket.on('error', () => upstream.destroy());
				}
			} catch {
				// Already failed and destroyed.
			}
		});
		socket.on('error', () => {
			destination?.destroy();
		});
	}
}
