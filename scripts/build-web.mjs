import { execFileSync } from 'node:child_process';
import { resolve } from 'node:path';
import { build } from 'vite';
import react from '@vitejs/plugin-react';

const target = 'wasm32-unknown-unknown';
const dir = resolve('target/dc-web');
const bindgen = process.env.WASM_BINDGEN || 'wasm-bindgen';
execFileSync('cargo', ['build', '--locked', '-p', 'deepseek-code-web', '--profile', 'lite',
  '--target', target, '--target-dir', dir], { stdio: 'inherit' });
execFileSync(bindgen, [resolve(dir, target, 'lite/deepseek_code_web.wasm'),
  '--target', 'web', '--out-dir', dir, '--out-name', 'agent'], { stdio: 'inherit' });

// No desktop plugins, bridge proxy, dev key or desktop public files.
await build({
  configFile: false, root: resolve('src/dc-web'), base: './', publicDir: false,
  plugins: [react()], worker: { format: 'es' },
  resolve: { alias: { 'dc-web-wasm': resolve(dir, 'agent.js') } },
  build: { outDir: resolve('dist/dc-web'), emptyOutDir: true },
});
