// Bundle the Cadence bot into a single runnable JS file.
import { build } from 'esbuild';
import { cpSync } from 'node:fs';

const result = await build({
	entryPoints: ['src/main.ts'],
	bundle: true,
	platform: 'node',
	target: 'node24',
	format: 'esm',
	outdir: 'dist',
	// Node builtins stay external; workspace packages and npm deps are bundled
	// so the runtime image needs no node_modules.
	outExtension: { '.js': '.mjs' },
	banner: {
		js: "import { createRequire } from 'node:module'; const require = createRequire(import.meta.url);",
	},
	metafile: true,
	logLevel: 'info',
});

// The dashboard is served from a sibling directory.
try {
	cpSync('../dashboard/dist', 'dist/dashboard', { recursive: true });
} catch {
	console.warn('dashboard/dist not built yet — run npm run build -w apps/dashboard');
}
console.log('bot bundled to apps/bot/dist/main.mjs');
