import { fireEvent, render, screen, within } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { useUIStore } from '../stores/useUIStore';
import { bridgeAPI, imAPI } from '../utils/tauriAPI';
import { listImChannels } from '../api/im';
import IMIntegrationPanel from './IMIntegrationPanel';

vi.mock('../api', () => ({ detectBridgePort: vi.fn().mockResolvedValue(30085) }));
vi.mock('../api/im', () => ({
  listImChannels: vi.fn().mockResolvedValue({ channels: [] }),
  startImChannelLogin: vi.fn(), getImChannelLoginStatus: vi.fn(),
  cancelImChannelLogin: vi.fn(), disconnectImChannel: vi.fn(),
}));
vi.mock('../utils/tauriAPI', () => ({
  bridgeAPI: {
    detect: vi.fn().mockResolvedValue([]), getCredentials: vi.fn().mockResolvedValue(null),
  },
  imAPI: {
    listConnections: vi.fn().mockResolvedValue([]),
    getConnectionStatus: vi.fn().mockResolvedValue({ status: 'disconnected' }),
    getMessageStats: vi.fn().mockResolvedValue([]),
    getPermissionMode: vi.fn().mockResolvedValue({ mode: 'open' }),
    getPendingPairingRequests: vi.fn().mockResolvedValue([]),
    getErrorLogs: vi.fn().mockResolvedValue([]),
    connectPlatform: vi.fn(),
    sendMessage: vi.fn(),
  },
}));

it.each(['Telegram', 'DingTalk'])('does not offer unsupported %s QR login', async name => {
  useUIStore.getState().setLanguage('en');
  render(<IMIntegrationPanel onClose={vi.fn()} />);
  const group = within(screen.getByRole('group', { name }));
  fireEvent.click(group.getByText(name));
  expect(group.queryByText('Connect with a QR code')).toBeNull();
  expect(group.getByText(/Manual setup/)).toBeInTheDocument();
});

it('shows the English setup fields, empty logs and bridge setup instructions', async () => {
  useUIStore.getState().setLanguage('en');
  render(<IMIntegrationPanel onClose={vi.fn()} />);
  expect(screen.getByRole('heading', { name: 'IM integration' })).toBeInTheDocument();

  const telegram = within(screen.getByRole('group', { name: 'Telegram' }));
  fireEvent.click(telegram.getByText('Telegram'));
  expect(telegram.getByLabelText('Bot token')).toHaveAttribute('placeholder', '123456:ABC-DEF...');
  fireEvent.click(telegram.getByRole('button', { name: 'Logs' }));
  expect(telegram.getByText('No errors logged. Check here if a connection or message fails.')).toBeInTheDocument();

  const bridge = within(screen.getByRole('group', { name: 'Lark Bridge' }));
  fireEvent.click(bridge.getByText('Lark Bridge'));
  expect(await bridge.findByText('No Feishu credentials found')).toBeInTheDocument();
  expect(bridge.getByRole('button', { name: 'Start bridge' })).toBeEnabled();
});

it('explains a failed connection, names the platform and preserves the server detail', async () => {
  useUIStore.getState().setLanguage('en');
  vi.mocked(imAPI.connectPlatform).mockRejectedValueOnce('invalid token: $&');
  render(<IMIntegrationPanel onClose={vi.fn()} />);
  const feishu = within(screen.getByRole('group', { name: 'Feishu' }));
  fireEvent.click(feishu.getByText('Feishu'));
  fireEvent.click(feishu.getByRole('button', { name: 'Connect' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(
    'Could not connect to Feishu. Check the credentials and try again. Details: invalid token: $&',
  );
});

it('does not ask for a chat ID for a webhook destination', async ({ onTestFinished }) => {
  useUIStore.getState().setLanguage('en');
  const original = vi.mocked(imAPI.getConnectionStatus).getMockImplementation()!;
  onTestFinished(() => { vi.mocked(imAPI.getConnectionStatus).mockImplementation(original); });
  vi.mocked(imAPI.getConnectionStatus).mockImplementation(async platform => ({
    platform, status: 'connected', last_connected_at: null, error_message: null,
  }));
  render(<IMIntegrationPanel onClose={vi.fn()} />);
  const feishu = within(screen.getByRole('group', {name: 'Feishu'}));
  fireEvent.click(feishu.getByText('Feishu'));
  const message = await feishu.findByLabelText('Write a message');
  expect(feishu.queryByLabelText('Chat ID')).toBeNull();
  fireEvent.change(message, {target: {value: 'hello'}});
  vi.mocked(imAPI.sendMessage).mockRejectedValueOnce(new Error('webhook rejected'));
  fireEvent.keyDown(message, {key: 'Enter'});
  expect(imAPI.sendMessage).toHaveBeenCalledWith('feishu', '', 'hello');
  const alert = await screen.findByRole('alert');
  expect(alert).toHaveTextContent('webhook rejected');
  expect(alert).not.toHaveTextContent(/chat ID/i);
  const telegram = within(screen.getByRole('group', {name: 'Telegram'}));
  fireEvent.click(telegram.getByText('Telegram'));
  expect(telegram.getByLabelText('Chat ID')).toBeInTheDocument();
});

it('opens webhook setup instead of submitting unsupported credentials and reports a resolved Feishu error', async () => {
  useUIStore.getState().setLanguage('en');
  vi.mocked(bridgeAPI.getCredentials).mockResolvedValueOnce({ app_id: 'fixture', app_secret: 'fixture', tenant: 'local' });
  vi.mocked(imAPI.connectPlatform).mockClear().mockResolvedValueOnce({
    id: '1', platform: 'feishu', config: { token: '', webhook_url: '' }, status: 'error', created_at: '', updated_at: '',
  });
  render(<IMIntegrationPanel onClose={vi.fn()} />);
  const bridge = within(screen.getByRole('group', {name: 'Lark Bridge'}));
  fireEvent.click(bridge.getByText('Lark Bridge'));
  fireEvent.click(await bridge.findByRole('button', { name: /Feishu.*Webhook URL/ }));
  expect(imAPI.connectPlatform).not.toHaveBeenCalled();
  const feishu = within(screen.getByRole('group', { name: 'Feishu' }));
  fireEvent.change(feishu.getByLabelText('Webhook URL'), { target: { value: 'https://example.invalid/hook' } });
  fireEvent.click(feishu.getByRole('button', { name: 'Connect' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('Could not connect to Feishu');
});

it('lists every real channel with its account and state', async () => {
  useUIStore.getState().setLanguage('en');
  const channel = (channel_id: string, display_name: string, extra = {}) => ({ channel_id, display_name, connected: false, state: { state: 'disconnected' }, accounts: [], ...extra }) as any;
  vi.mocked(listImChannels).mockResolvedValueOnce({ owner: 'dcl im run', channels: [
    channel('feishu', 'Feishu CN', { connected: true, accounts: [{ account_id: 'a1', display_name: 'Bot' }] }),
    channel('slack', 'Slack', { accounts: [{ account_id: 'a2' }] }),
    channel('discord', 'Discord'),
    channel('qq', 'QQ'),
    channel('lark', 'Lark', { state: { state: 'token_expired', account_id: 'a3', message: 'sign in again' } }),
  ] });
  render(<IMIntegrationPanel onClose={vi.fn()} />);
  const list = within(await screen.findByRole('region', { name: 'Channels' }));
  expect(await list.findByText('Connected as Bot')).toBeInTheDocument();
  expect(list.getByText('a2 (Account saved, not connected in this app)')).toBeInTheDocument();
  expect(list.getByText(/dcl im login qq/)).toBeInTheDocument();
  expect(list.getByText('Discord')).toBeInTheDocument();
  expect(list.getByText(/dcl im login discord/)).toBeInTheDocument();
  expect(list.getByText(/sign in again/)).toBeInTheDocument();
  expect(list.getByText(/^dcl im run handles/)).toBeInTheDocument();
});
