import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it, vi } from 'vitest';
import WorkDetails from '../../features/trajectory/WorkDetails';
import { copyToClipboard } from '../../utils/clipboard';
import { useUIStore } from '../../stores/useUIStore';
import RequestErrorCard from './RequestErrorCard';
import zh from '../../locales/zh.json';
vi.mock('../../utils/clipboard', () => ({ copyToClipboard: vi.fn().mockResolvedValue(true) }));
vi.mock('../MarkdownRenderer', () => ({ default: ({ content }: { content: string }) => <p>{content}</p> }));

it('keeps the answer, expands raw error text and copies status with details', async () => {
  useUIStore.getState().setLanguage('en');
  const user = userEvent.setup();
  const detail = '{"detail":"The model is not supported. <script>test</script>"}';
  render(<WorkDetails message={{ content: '已读取 package.json。', requestError: { status: 400, detail } }} index={0} live={false} />);
  expect(screen.getByText('已读取 package.json。')).toBeInTheDocument();
  expect(screen.getByRole('alert')).toHaveTextContent('Request failed');
  expect(screen.getByText('HTTP 400')).toBeInTheDocument();
  expect(screen.queryByText(detail)).not.toBeInTheDocument();
  await user.click(screen.getByRole('button', { name: 'Show more' }));
  expect(screen.getByText(detail)).toBeInTheDocument();
  await user.click(screen.getByRole('button', { name: 'Copy' }));
  expect(copyToClipboard).toHaveBeenCalledWith(`${detail}\nStatus: 400`);
  expect(screen.getByText('Copied')).toBeInTheDocument();
  await user.click(screen.getByRole('button', { name: 'Show less' }));
  expect(screen.queryByText(detail)).not.toBeInTheDocument();
});

it('uses the selected language for the collapsed error and disclosure', () => {
  useUIStore.getState().setLanguage('zh');
  render(<RequestErrorCard error={{ status: 400, detail: 'Bad Request' }} />);
  expect(screen.getByRole('alert')).toHaveTextContent(zh.chat.requestFailed);
  expect(screen.getByRole('button', { name: zh.chatChrome.showMore })).toHaveAttribute('aria-expanded', 'false');
});
