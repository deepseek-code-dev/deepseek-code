import React from 'react';
import { describe, expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import MessageList from './MessageList';

const baseProps = {
  expandedMessages: new Set<number>(), editingMessageIdx: null, editingContent: '',
  compactStatus: { state: 'idle' }, onToggleExpand: vi.fn(),
  messageContentRefs: { current: new Map<number, HTMLDivElement>() }, t: (key: string) => key,
};

describe('reply indicator', () => {
  it('spins the reply logo as soon as the assistant placeholder appears', () => {
    render(<MessageList {...baseProps} loading messages={[{ role: 'user', content: 'Question' }, { role: 'assistant', content: '' }]} />);
    expect(screen.getByRole('status')).toHaveTextContent('Working…');
    expect(screen.getByRole('status').querySelector('svg')).toHaveClass('deepseek-code-logo-spin');
  });

  it('keeps the indicator while the model is thinking without visible output', () => {
    render(<MessageList {...baseProps} loading messages={[
      { role: 'user', content: 'Question' },
      { role: 'assistant', content: '', thinking: 'Reasoning in progress', isThinking: true },
    ]} />);
    expect(screen.getByRole('status')).toHaveTextContent('Thinking...');
    expect(screen.getByRole('status').querySelector('svg')).toHaveClass('deepseek-code-logo-spin');
  });

  it.each([false, true])('keeps one visible status through search, fetch and the wait for text (reading=%s)', readingMode => {
    const turn = { turnId: 't', startedAt: 'start', status: 'running' };
    const view = (changes = {}, loading = true) => <MessageList {...baseProps} loading={loading} readingMode={readingMode}
      messages={[{ role: 'user', content: 'Question' }, { role: 'assistant', content: '', turn, ...changes }]} />;
    const { rerender, container } = render(view());
    const search = { id: 's', name: 'WebSearch', status: 'running', input: { query: 'test' } };
    const fetch = { id: 'f', name: 'WebFetch', status: 'running', input: {} };
    const done = { ...search, status: 'done' };
    const toolCalls = [done, { ...fetch, status: 'done' }];
    for (const tools of [[], [search], [done], [done, fetch], toolCalls]) {
      rerender(view({ toolCalls: tools, requestSnapshots: [{ source: 'web_search', responseBlocks: [{ type: 'text', text: 'auxiliary' }] }] }));
      expect(screen.getByRole('status')).toHaveTextContent('Working…');
      expect(screen.getByText('Working…')).not.toHaveClass('sr-only');
      expect(screen.getByRole('status').querySelector('.deepseek-code-logo-spin')).toBeInTheDocument();
      expect(screen.queryByText(/Thinking/)).toBeNull();
    }
    rerender(view({ toolCalls, content: 'Answer' }));
    expect(screen.queryByRole('status')).toBeNull();
    expect(screen.getByText('Answer')).toBeVisible();
    expect(container.querySelector('.deepseek-code-logo-spin')).toBeInTheDocument();
    rerender(view({ toolCalls, content: 'Answer' }, false));
    expect(container.querySelector('.deepseek-code-logo')).toBeNull();
  });

  it('resumes waiting after commentary and a tool, not stale reasoning', () => {
    const assistant = { role: 'assistant', content: 'Checking', thinking: 'Earlier', isThinking: true,
      toolCalls: [{ id: 'x', name: 'Read', input: {}, status: 'done', textBefore: 'Checking' }] };
    render(<MessageList {...baseProps} loading messages={[assistant, { role: 'user', pendingSteer: true, content: 'Also this' }]} />);
    expect(screen.getByRole('status')).toHaveTextContent('Working…');
  });

  it.each(['completed', 'cancelled', 'failed'])('stops on a %s timing event before loading clears', status => {
    const turn = { turnId: 't', startedAt: 'start', endedAt: 'end', elapsedMs: 1500, status };
    const { container } = render(<MessageList {...baseProps} loading messages={[{ role: 'assistant', content: '', turn }]} />);
    expect(screen.queryByRole('status')).toBeNull();
    expect(container.querySelector('.deepseek-code-logo')).toBeNull();
    expect(screen.getByLabelText('Turn duration')).toBeVisible();
  });

  it('shows waiting for hidden search in reading mode and clears on local stop', () => {
    const messages = [{ role: 'assistant', content: '', searchStatus: 'Searching' }];
    const { rerender } = render(<MessageList {...baseProps} loading readingMode messages={messages} />);
    expect(screen.getByRole('status')).toHaveTextContent('Working…');
    rerender(<MessageList {...baseProps} loading={false} readingMode messages={messages} />);
    expect(screen.queryByRole('status')).toBeNull();
  });

  it('renders the indicator for the running answer in reading mode', () => {
    const { container } = render(<MessageList {...baseProps} loading readingMode messages={[
      { role: 'user', content: 'Question' },
      { role: 'assistant', content: '', thinking: 'Reasoning in progress', isThinking: true },
    ]} />);
    expect(container.querySelector('[data-message-index="1"]')).toBeInTheDocument();
    expect(screen.getByRole('status')).toHaveTextContent('Working…');
    expect(screen.queryByText('Reasoning in progress')).not.toBeInTheDocument();
  });
});
