import { describe, expect, it, vi } from 'vitest';
import { createServer, request } from 'node:http';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { once, EventEmitter } from 'node:events';
import { join } from 'node:path';
import { isTrustedDevRequest } from './devServerGuard';

const LAN = '192.168.31.151';

describe('dev server Bridge proxy guard', () => {
  it('uses the Bridge state key for protected requests and rereads it after rotation', async () => {
    vi.doMock('vite', () => ({ defineConfig: (config: unknown) => config, loadEnv: () => ({}) }));
    vi.doMock('@vitejs/plugin-react', () => ({ default: () => ({}) }));
    const { default: config } = await import('./vite.config');
    const proxy = new EventEmitter();
    const options = await config({ mode: 'development', command: 'serve' });
    options.server.proxy['/api'].configure(proxy);
    mkdirSync('temp', { recursive: true });
    const dir = mkdtempSync('temp/dev-proxy-');
    vi.stubEnv('DEEPSEEK_CODE_DATA_DIR', dir);
    let key = 'first';
    const host = createServer((req, res) => {
      res.writeHead(req.url === '/api/health' || req.headers.authorization === `Bearer ${key}` ? 200 : 401).end();
    });
    try {
      host.listen(0, '127.0.0.1');
      await once(host, 'listening');
      const address = host.address();
      if (!address || typeof address === 'string') throw new Error('Expected a TCP listener');
      const get = async (path: string) => {
        const req = request({ hostname: '127.0.0.1', port: address.port, path });
        proxy.emit('proxyReq', req);
        req.end();
        const [response] = await once(req, 'response');
        response.resume();
        return response.statusCode;
      };
      mkdirSync(join(dir, 'state'));
      writeFileSync(join(dir, 'dev-bridge-key'), 'stale');
      expect(await get('/api/health')).toBe(200);
      expect(await get('/api/conversations')).toBe(401);
      for (key of ['first', 'rotated']) {
        writeFileSync(join(dir, 'state', 'dev-bridge-key'), `${key}\n`);
        expect(await get('/api/conversations')).toBe(200);
      }
    } finally {
      host.close();
      vi.unstubAllEnvs();
      vi.doUnmock('vite');
      vi.doUnmock('@vitejs/plugin-react');
      rmSync(dir, { recursive: true });
    }
  });

  it('keeps loopback requests working', () => {
    expect(isTrustedDevRequest('127.0.0.1', '127.0.0.1:5200', undefined, undefined)).toBe(true);
    expect(isTrustedDevRequest('127.0.0.1', 'localhost:5200', 'http://localhost:5200', 'same-origin')).toBe(true);
  });

  it('rejects other hosts while bound to loopback', () => {
    expect(isTrustedDevRequest('127.0.0.1', `${LAN}:5200`, undefined, undefined)).toBe(false);
    expect(isTrustedDevRequest('127.0.0.1', 'evil.com:5200', undefined, undefined)).toBe(false);
  });

  it('trusts IP literals when bound to all interfaces', () => {
    for (const bound of ['0.0.0.0', '::']) {
      expect(isTrustedDevRequest(bound, `${LAN}:5200`, `http://${LAN}:5200`, 'same-origin')).toBe(true);
      expect(isTrustedDevRequest(bound, '[fe80::1]:5200', undefined, undefined)).toBe(true);
      expect(isTrustedDevRequest(bound, '127.0.0.1:5200', undefined, undefined)).toBe(true);
    }
  });

  it('refuses DNS names and rebinding-style origins when bound to all interfaces', () => {
    expect(isTrustedDevRequest('0.0.0.0', 'evil.com:5200', 'http://evil.com:5200', 'same-origin')).toBe(false);
    expect(isTrustedDevRequest('0.0.0.0', `${LAN}:5200`, 'http://evil.com', 'cross-site')).toBe(false);
    expect(isTrustedDevRequest('0.0.0.0', `${LAN}:5200`, 'null', 'same-origin')).toBe(false);
  });

  it('trusts only the bound address when it is a concrete non-loopback IP', () => {
    expect(isTrustedDevRequest(LAN, `${LAN}:5200`, undefined, undefined)).toBe(true);
    expect(isTrustedDevRequest(LAN, '192.168.31.9:5200', undefined, undefined)).toBe(false);
    expect(isTrustedDevRequest(LAN, 'localhost:5200', undefined, undefined)).toBe(true);
  });
});
