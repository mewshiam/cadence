import net from 'node:net';

/**
 * Minimal HTTP forward-proxy for tests: records requests, answers plain
 * HTTP requests with a fixed response, and tunnels CONNECT requests to the
 * real destination.
 */
export class HttpProxyTestServer {
	server: net.Server;
	port = 0;
	httpRequests: { host: string; port: number; path: string; at: number }[] = [];
	connectRequests: { host: string; port: number; at: number }[] = [];

	constructor(private responder?: (req: { host: string; port: number; path: string }) => string) {
		this.server = net.createServer((socket) => this.handle(socket));
	}

	async listen(): Promise<number> {
		await new Promise<void>((resolve) => this.server.listen(0, '127.0.0.1', resolve));
		const addr = this.server.address();
		if (addr && typeof addr === 'object') this.port = addr.port;
		return this.port;
	}

	close(): void {
		this.server.close();
	}

	private handle(socket: net.Socket): void {
		let buffer = Buffer.alloc(0);
		let mode: 'http' | 'tunnel' = 'http';
		let upstream: net.Socket | null = null;
		socket.on('data', (chunk: Buffer) => {
			buffer = Buffer.concat([buffer, chunk]);
			if (mode === 'tunnel') return;
			const head = buffer.toString('latin1');
			const lineEnd = head.indexOf('\r\n');
			if (lineEnd < 0) return;
			const [method, target] = head.slice(0, lineEnd).split(' ');
			if (method === 'CONNECT') {
				const [host, portStr] = target.split(':');
				const port = Number(portStr || 443);
				this.connectRequests.push({ host: host!, port, at: Date.now() });
				buffer = Buffer.alloc(0);
				const upstreamSocket = net.connect({ host: host!, port }, () => {
					socket.write('HTTP/1.1 200 Connection Established\r\n\r\n');
					upstreamSocket.pipe(socket);
					socket.pipe(upstreamSocket);
				});
				upstream = upstreamSocket;
				upstreamSocket.on('error', () => socket.destroy());
				mode = 'tunnel';
				return;
			}
			// Plain HTTP proxying: absolute-form request line.
			const headerEnd = head.indexOf('\r\n\r\n');
			if (headerEnd < 0) return;
			buffer = Buffer.alloc(0);
			try {
				const url = new URL(target);
				this.httpRequests.push({ host: url.hostname, port: Number(url.port || 80), path: url.pathname, at: Date.now() });
				if (this.responder) {
					socket.write(this.responder({ host: url.hostname, port: Number(url.port || 80), path: url.pathname }));
					return;
				}
				const upstreamSocket = net.connect({ host: url.hostname, port: Number(url.port || 80) }, () => {
					upstreamSocket.write(head.slice(0, headerEnd + 4));
					upstreamSocket.pipe(socket);
					socket.pipe(upstreamSocket);
				});
				upstream = upstreamSocket;
				upstreamSocket.on('error', () => socket.destroy());
				mode = 'tunnel';
			} catch {
				socket.write('HTTP/1.1 400 Bad Request\r\n\r\n');
				socket.end();
			}
		});
		socket.on('error', () => upstream?.destroy());
		socket.on('close', () => upstream?.destroy());
	}
}
