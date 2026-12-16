import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { getAnalyticsSummary, getAnalyticsRange, getAnalyticsRecentEvents } from '../api';
import { useUIStore } from '../stores/useUIStore';
import AnalyticsPanel from './AnalyticsPanel';

vi.mock('../api', () => ({
  getAnalyticsSummary: vi.fn().mockResolvedValue({ success: false }),
  getAnalyticsRange: vi.fn().mockResolvedValue({ success: true, stats: [] }),
  getAnalyticsEventCounts: vi.fn().mockResolvedValue({ success: true, counts: [
    { event_type: 'message_sent', count: 2 }, { event_type: 'custom_event', count: 1 },
  ] }),
  getAnalyticsRecentEvents: vi.fn().mockResolvedValue({ success: true, events: [] }),
}));
beforeEach(() => {
  useUIStore.getState().setLanguage('en');
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: true, json: async () => ({
    daily_trend: [], usage_stats: { daily_usage: 999, daily_budget: 100 },
  }) }));
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it('labels known events, preserves custom events and suggests what to do when there is no activity', async () => {
  render(<AnalyticsPanel onClose={vi.fn()} />);
  expect(screen.getByRole('heading', { name: 'Usage statistics' })).toBeInTheDocument();
  expect(await screen.findByText('Message sent')).toBeInTheDocument();
  expect(screen.getByText('custom_event')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Trends' }));
  expect(screen.getByRole('heading', { name: 'Output tokens over time' })).toBeInTheDocument();
  expect(screen.getAllByText(/No activity in this period\./)).toHaveLength(2);
  expect(screen.getAllByText('Not reported')).toHaveLength(2);
  fireEvent.click(screen.getByRole('button', { name: 'Events' }));
  expect(screen.getByText('No events yet. Send a message to see activity here.')).toBeInTheDocument();
});

it('keeps the overview mounted during period changes and ignores late replies', async () => {
  const summary = { total_messages: 17, total_conversations: 5, total_tokens_input: 101, total_tokens_output: 28,
    total_tools: 0, total_errors: 0, total_voice_inputs: 0, streak_days: 2, avg_daily_tokens: 4.3, avg_daily_messages: 0.57 };
  vi.mocked(getAnalyticsSummary).mockResolvedValueOnce({ success: true, summary });
  vi.mocked(getAnalyticsRange).mockResolvedValueOnce({ success: true, stats: [
    { tokens_input: 30, tokens_output: 19 }, { tokens_input: 71, tokens_output: 9 },
  ] });
  render(<AnalyticsPanel onClose={vi.fn()} />);
  expect(await screen.findByText('80')).toBeInTheDocument();
  expect(await screen.findByText('You have used 80% of your daily budget.')).toBeInTheDocument();
  expect(screen.getAllByText('Not reported')).toHaveLength(3);
  const card = screen.getByText('17');
  let resolve!: (result: unknown) => void;
  vi.mocked(getAnalyticsSummary).mockReturnValueOnce(new Promise(done => { resolve = done; }))
    .mockResolvedValueOnce({ success: true, summary: { ...summary, total_messages: 42 } });
  fireEvent.click(screen.getByRole('button', { name: '90 days' }));
  expect(card).toBeInTheDocument();
  expect(card.closest('[aria-busy]')).toHaveAttribute('aria-busy', 'true');
  fireEvent.click(screen.getByRole('button', { name: '30 days' }));
  expect(await screen.findByText('42')).toBeInTheDocument();
  await act(async () => resolve({ success: true, summary }));
  expect(screen.getByText('42')).toBeInTheDocument();
  expect(fetch).toHaveBeenCalledTimes(1);
});

it('counts both UTC endpoints and excludes older events from the selected period', async () => {
  vi.setSystemTime(new Date('2026-03-11T00:15:00Z'));
  const events = ['2026-03-04', '2026-03-05', '2026-03-11'].map(date => ({
    id: date, timestamp: `${date}T00:00:00Z`, event_type: date,
  }));
  vi.mocked(getAnalyticsRecentEvents).mockResolvedValueOnce({ success: true, events }).mockResolvedValueOnce({ success: true, events });
  render(<AnalyticsPanel onClose={vi.fn()} />);
  fireEvent.click(screen.getByRole('button', { name: 'Events' }));
  expect(await screen.findByText('2026-03-04')).toBeInTheDocument();
  expect(getAnalyticsRange).toHaveBeenLastCalledWith('2026-02-10', '2026-03-11');
  await act(async () => { fireEvent.click(screen.getByRole('button', { name: '7 days' })); });
  expect(getAnalyticsRange).toHaveBeenLastCalledWith('2026-03-05', '2026-03-11');
  expect(screen.queryByText('2026-03-04')).not.toBeInTheDocument();
  expect(screen.getByText('2026-03-05')).toBeInTheDocument();
  expect(screen.getByText('2026-03-11')).toBeInTheDocument();
});

it('does not present stale counts as the selected period after a failed refresh', async () => {
  render(<AnalyticsPanel onClose={vi.fn()} />);
  expect(await screen.findByText('Message sent')).toBeInTheDocument();
  vi.mocked(getAnalyticsSummary).mockRejectedValueOnce(new Error('offline'));
  fireEvent.click(screen.getByRole('button', { name: '7 days' }));
  const retry = await screen.findByRole('button', { name: 'Retry' });
  expect(screen.queryByText('Message sent')).not.toBeInTheDocument();
  fireEvent.click(retry);
  expect(await screen.findByText('Message sent')).toBeInTheDocument();
  expect(getAnalyticsSummary).toHaveBeenLastCalledWith(7);
});
