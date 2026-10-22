import adapter from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';
import { defineConfig } from 'vitest/config';

// Tauri serves the static build; dev runs on a fixed port that tauri.conf.json points at.
export default defineConfig({
	plugins: [sveltekit({ adapter: adapter() })],
	clearScreen: false,
	server: { port: 1420, strictPort: true, host: '127.0.0.1', watch: { ignored: ['**/src-tauri/**'] } },
	test: { include: ['src/**/*.test.ts'] }
});
