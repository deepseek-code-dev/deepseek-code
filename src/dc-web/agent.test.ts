import { afterEach, expect, it, vi } from 'vitest';
import { action, conversation, maxBytes, safeUrl } from './agent';

afterEach(() => vi.unstubAllGlobals());

it('only sends to explicitly supplied HTTPS or loopback model URLs', () => {
  expect(safeUrl('http://[::1]:8100/v1')).toBe('http://[::1]:8100/v1');
  for (const bad of ['http://model.test', 'javascript:alert(1)', 'https://a:b@model.test', 'https://model.test/?token=test']) {
    expect(() => safeUrl(bad)).toThrow();
  }
});

it('limits workspace names and measures the UTF-8 file size', () => {
  for (const path of ['..', '/absolute', '../a', 'a/../b', 'c:\\file', 'a//b', 'a\0']) {
    expect(() => action('read_file', JSON.stringify({ path }))).toThrow();
  }
  expect(() => action('write_file', JSON.stringify({ path: 'file', content: '中'.repeat(maxBytes / 2) }))).toThrow();
  expect(action('read_file', '{"path":"src/main.ts"}')).toEqual({ name: 'read_file', path: 'src/main.ts' });
});

it('waits for an approval result, sends tool replies in order and omits tools on the last round', async () => {
  const request = vi.fn().mockResolvedValueOnce(Response.json({ choices: [{ message: {
    tool_calls: [{ id: 'op', function: { name: 'read_file', arguments: '{"path":"doc"}' } }],
  } }] })).mockResolvedValueOnce(Response.json({ choices: [{ message: { content: 'done' } }] }))
    .mockResolvedValueOnce(new Response(null, { status: 429 }));
  vi.stubGlobal('fetch', request);
  const approval = vi.fn().mockResolvedValue('Denied by user');
  const agent = conversation({ provider: { endpoint: 'https://example.org', model: 'model', key: '' }, messages: [] }, approval);
  expect(await agent.request(true)).toEqual(['read_file']);
  expect(approval).not.toHaveBeenCalled();
  await agent.execute('read_file', 0);
  expect(approval).toHaveBeenCalledWith({ name: 'read_file', path: 'doc' });
  expect(await agent.request(false)).toBe('done');
  const { body, redirect } = request.mock.calls[1][1];
  expect(redirect).toBe('error');
  expect(JSON.parse(body).tools).toBeUndefined();
  expect(JSON.parse(body).messages.at(-1)).toEqual({ role: 'tool', content: 'Denied by user', tool_call_id: 'op' });
  await expect(agent.request(false)).rejects.toThrow('HTTP 429');
});
