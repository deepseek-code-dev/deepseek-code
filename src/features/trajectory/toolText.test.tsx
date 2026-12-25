import { render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import ToolOutput from './ToolOutput';
import { toolOutput } from './model';

const cases: [string, unknown, string][] = [
  ['Read', { content: '     1\talpha\n     2\tbeta', lines: 2, truncated: false }, '     1\talpha\n     2\tbeta'],
  ['Glob', { content: 'a.ts\nb.ts', files: ['a.ts', 'b.ts'], count: 2, truncated: false }, 'a.ts\nb.ts'],
  ['Grep', { mode: 'content', content: 'a.ts:3:const a', files: ['a.ts'], numFiles: 1, count: 1, truncated: false }, 'a.ts:3:const a'],
  ['WebSearch', { query: 'q', results: [{ title: 'T', url: 'https://a.example', snippet: 'S' }, { title: '', url: 'https://b.example' }], summary: 'Sum' }, '1. T\n   https://a.example\n   S\n2. https://b.example\nSum'],
  ['WebSearch', { groups: [{ query: 'q1', results: [{ title: 'T' }] }, { query: 'q2', error: 'timeout' }], duplicates_dropped: 0 }, 'q1\n1. T\n\nq2\ntimeout'],
  ['WebFetch', { success: true, url: 'https://a.example', status: 200, content: 'Page' }, 'Page'],
  ['WebFetch', { success: false, status: 403, error: 'Forbidden', content: 'Denied' }, 'HTTP 403\nForbidden\nDenied'],
  ['TodoWrite', { note: 'n', todos: [{ content: 'a', status: 'completed' }, { content: 'b', status: 'in_progress' }, { content: 'c', status: 'pending' }] }, '✓ a\n▸ b\n○ c'],
];

describe('Built-in tool output', () => {
  it.each(cases)('%s shows and copies text', (name, value, expected) => {
    for (const result of [value, JSON.stringify(value), JSON.stringify(value, null, 2)]) {
      const { container, unmount } = render(<ToolOutput name={name} result={result} />);
      expect(container.textContent).toBe(expected);
      expect(toolOutput({ name, result })).toBe(expected);
      unmount();
    }
  });
  it('keeps the reason of a failure and what a hook added', () => {
    const failed = `Error: ${JSON.stringify({ content: 'File not found: a', is_error: true }, null, 2)}`;
    expect(toolOutput({ name: 'Read', result: failed })).toBe('File not found: a');
    expect(toolOutput({ name: 'Read', result: `${JSON.stringify({ content: '1\ta' }, null, 2)}\nHook: ok` })).toBe('1\ta\nHook: ok');
  });
  it('leaves other results as they are', () => {
    const image = { content: 'Image', image: { data: 'x' } };
    expect(toolOutput({ name: 'Read', result: image })).toBe(JSON.stringify(image, null, 2));
    expect(toolOutput({ name: 'mcp__a__read', result: { content: 'x' } })).toBe(JSON.stringify({ content: 'x' }, null, 2));
    expect(toolOutput({ name: 'Glob', result: 'plain' })).toBe('plain');
    expect(toolOutput({ name: 'WebSearch', result: '[1]' })).toBe('[1]');
  });
});
