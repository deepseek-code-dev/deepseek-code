import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import WorkDetails from './WorkDetails';
import { toolArguments, toolSummary } from './toolArguments';
import { useGeneralSettingsStore } from '../../stores/useGeneralSettingsStore';
import { useWorkspaceModeStore } from '../../stores/useWorkspaceModeStore';

const call = (name: string, input: unknown) => ({ id: name, name, status: 'done', input, result: 'ok' });

describe('main tool arguments', () => {
  it.each([
    ['WebFetch', { url: 'https://example.com/a', prompt: 'Find\n the price' }, 'https://example.com/a · Find the price'],
    ['WebFetch', { urls: ['https://a.example', 'https://b.example', 'https://c.example'], prompt: 'Compare' }, 'https://a.example +2 · Compare'],
    ['WebSearch', { queries: ['weather', 'wind'] }, 'weather +1'],
    ['Read', { file_path: '/home/me/project/src/app/main.ts', offset: 10, limit: 20 }, '…/src/app/main.ts:10-29'],
    ['Read', { files: [{ file_path: 'a.ts', limit: 5 }, { file_path: 'b.ts' }] }, 'a.ts:1-5 +1'],
    ['Grep', { pattern: 'foo', path: 'src', output_mode: 'content', head_limit: 5 }, 'foo · src'],
    ['Grep', { searches: [{ pattern: 'foo', path: 'src' }, { pattern: 'bar' }] }, 'foo +1'],
    ['Glob', { patterns: ['*.ts', '*.tsx'], path: 'src' }, '*.ts +1 · src'],
    ['ApplyPatch', { patch: '*** Begin Patch\n*** Update File: src/a.ts\n@@\n-x\n+y\n*** Add File: src/b.ts\n+z\n*** End Patch' }, 'src/a.ts +1'],
    ['SQLite', { sql: 'select 1', path: 'data.db', max_rows: 5 }, 'select 1 · data.db'],
    ['TodoWrite', { todos: [{ content: 'One', status: 'completed' }, { content: 'Two', status: 'in_progress' }] }, 'Two +1'],
    ['Agent', { description: 'Look around', subagent_type: 'Explore', prompt: 'Long text' }, 'Look around · Explore'],
    ['Bash', { command: 'npm test\nnpm run build' }, 'npm test'],
    ['Bash', { command: 'npm test', description: 'Run tests' }, 'Run tests'],
    ['Bash', { commands: [{ command: 'git status' }, { command: 'npm test' }] }, 'git status +1'],
    ['SSH', { action: 'exec', name: 'box', command: 'uptime', password: 'hunter2' }, 'exec · box · uptime'],
    ['mcp__shop__order', { item: 'tea', count: 2, api_key: 'hunter2', options: { a: 1 }, note: 'hot', extra: 1 }, 'item: tea · count: 2 · note: hot'],
    ['TodoRead', {}, ''],
    ['WebFetch', undefined, ''],
  ])('%s %j reads "%s"', (name, input, text) => {
    expect(toolSummary(call(name, input))).toBe(text);
  });

  it('shortens long values without breaking characters and never lists secrets', () => {
    expect(toolSummary(call('WebFetch', { url: 'https://example.com', prompt: '😀'.repeat(150) }))).toBe(`https://example.com · ${'😀'.repeat(100)}…`);
    const args = toolArguments(call('mcp__x__login', { user: 'me', password: 'hunter2', auth_token: 'hunter2' }));
    expect(args.map(arg => arg.name)).toEqual(['user']);
  });
});

describe('tool rows', () => {
  beforeEach(() => {
    useWorkspaceModeStore.setState({ mode: 'code' });
    useGeneralSettingsStore.setState({ workDetailsByMode: { chat: 'standard', work: 'standard', study: 'standard', code: 'detailed' } });
  });
  const open = (tool: any) => {
    const view = render(<WorkDetails message={{ role: 'assistant', content: '', toolCalls: [tool] }} index={0} live={false} />);
    fireEvent.click(view.container.querySelector('.chat-tool-run > button')!);
    return view;
  };

  it('shows the address and prompt of a fetch in the row and by name when opened', () => {
    const { container } = open(call('WebFetch', { url: 'https://example.com/a', prompt: 'Find the price', offset: 7 }));
    const row = screen.getByRole('button', { name: /WebFetch · https:\/\/example.com\/a · Find the price/ });
    fireEvent.click(row);
    expect([...container.querySelectorAll('dt')].map(node => node.textContent)).toEqual(['url', 'prompt']);
    expect([...container.querySelectorAll('dd')].map(node => node.textContent)).toEqual(['https://example.com/a', 'Find the price']);
    expect(screen.getByRole('button', { name: 'Copy arguments' })).toBeInTheDocument();
  });

  it('shows no braces for a call without arguments', () => {
    const { container } = open(call('TodoRead', {}));
    const row = screen.getByRole('button', { name: /TodoRead/ });
    expect(row).not.toHaveTextContent('{');
    fireEvent.click(row);
    expect(container.querySelector('pre')).toHaveTextContent('(no arguments)');
  });
});
