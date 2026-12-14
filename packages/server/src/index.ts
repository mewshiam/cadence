import Fastify, { type FastifyInstance } from 'fastify';
import fastifyStatic from '@fastify/static';
import { WebSocketServer, type WebSocket } from 'ws';
import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { buildAuthContext, originGuard } from './auth.js';
import type { ApiDeps } from './routes.js';
import { registerRoutes } from './routes.js';
import { RealtimeHub } from './state.js';

export interface ServerOptions {
	host: string;
	port: number;
	/** Directory of the built dashboard SPA (apps/dashboard/dist). */
	dashboardDir?: string;
}

/**
 * Create the web server: JSON API + WebSocket realtime + the dashboard SPA,
 * all on one port behind session authentication.
 */
export async function createWebServer(deps: ApiDeps, opts: ServerOptions): Promise<FastifyInstance> {
	const app = Fastify({ logger: false, bodyLimit: 16 * 1024 * 1024 });
	const hub = deps.hub;

	// Auth context on every request; origin guard for mutations.
	app.addHook('preHandler', async (req, reply) => {
		req.auth = buildAuthContext(req, deps.users, deps.permissions);
		await originGuard(req, reply);
	});

	registerRoutes(app, deps);

	// Periodic stats broadcast.
	const statsInterval = setInterval(() => {
		hub.broadcast({ t: 'stats', data: hub.statsView() } as never);
	}, deps.config.get().advanced.statsIntervalSec * 1000);
	app.addHook('onClose', () => clearInterval(statsInterval));

	// Static dashboard (SPA) — served after /api routes.
	if (opts.dashboardDir && existsSync(join(opts.dashboardDir, 'index.html'))) {
		await app.register(fastifyStatic, {
			root: opts.dashboardDir,
			prefix: '/',
			maxAge: '1h',
		});
		app.setNotFoundHandler((req, reply) => {
			if (req.url.startsWith('/api/')) {
				void reply.code(404).send({ error: 'Not found' });
				return;
			}
			// SPA fallback for client-side routes.
			void reply.sendFile('index.html');
		});
	}

	await app.listen({ host: opts.host, port: opts.port });

	// WebSocket realtime channel on the same port.
	const wss = new WebSocketServer({ noServer: true });
	app.server.on('upgrade', (req, socket, head) => {
		const url = req.url ?? '';
		if (!url.startsWith('/ws')) return;
		const fakeReq = { headers: req.headers, method: 'GET', url } as never;
		const auth = buildAuthContext(fakeReq, deps.users, deps.permissions);
		if (!auth.actor) {
			socket.write('HTTP/1.1 401 Unauthorized\r\n\r\n');
			socket.destroy();
			return;
		}
		wss.handleUpgrade(req, socket, head, (ws: WebSocket) => {
			hub.register(ws);
			ws.send(JSON.stringify({ t: 'snapshot', data: hub.snapshot() }));
		});
	});

	return app;
}

export { RealtimeHub } from './state.js';
