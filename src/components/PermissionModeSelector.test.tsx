import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import PermissionModeSelector from './PermissionModeSelector';
import { useChatStore } from '../stores/useChatStore';
import { getHostPermissionMode, sessionBashPermission, updateHostPermissionMode } from '../api';

vi.mock('../api', () => ({ sessionBashPermission: vi.fn(), getHostPermissionMode: vi.fn(), updateHostPermissionMode: vi.fn() }));

beforeEach(() => {
  vi.resetAllMocks();
  localStorage.clear();
  useChatStore.getState().setPermissionMode('ask_permissions');
  vi.mocked(getHostPermissionMode).mockResolvedValue({ mode: 'ask_permissions', bypass_available: true });
});

it('reads and revokes Bash permission for the selected conversation', async () => {
  vi.mocked(sessionBashPermission).mockResolvedValueOnce({ allowed: true }).mockResolvedValueOnce({ allowed: false });
  render(<PermissionModeSelector conversationId="current-session" />);
  fireEvent.click(screen.getByRole('button', { name: 'Ask permissions' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Revoke session Bash permission' }));
  await waitFor(() => expect(screen.getByText('Session Bash: Not granted')).toBeInTheDocument());
  expect(sessionBashPermission).toHaveBeenCalledWith('current-session', true);
});

it('keeps the current mode when the backend rejects bypass and displays the reason', async () => {
  localStorage.setItem('permission_bypass_confirmed', 'true');
  vi.mocked(updateHostPermissionMode).mockRejectedValue(new Error('Start Desktop with --allow-dangerously-skip-permissions to enable bypass'));
  render(<PermissionModeSelector />);
  fireEvent.click(screen.getByRole('button', { name: 'Ask permissions' }));
  fireEvent.click(screen.getByRole('button', { name: /Bypass permissions/ }));
  expect(await screen.findByRole('alert')).toHaveTextContent('--allow-dangerously-skip-permissions');
  expect(useChatStore.getState().permissionMode).toBe('ask_permissions');
  expect(localStorage.getItem('permission_mode')).toBe('ask_permissions');
});

it('changes the label only after backend confirmation', async () => {
  localStorage.setItem('permission_bypass_confirmed', 'true');
  let resolve!: (value: { mode: string; bypass_available: boolean }) => void;
  vi.mocked(updateHostPermissionMode).mockImplementation(() => new Promise(done => { resolve = done; }));
  render(<PermissionModeSelector />);
  fireEvent.click(screen.getByRole('button', { name: 'Ask permissions' }));
  fireEvent.click(screen.getByRole('button', { name: /Bypass permissions/ }));
  expect(useChatStore.getState().permissionMode).toBe('ask_permissions');
  expect(screen.getByRole('button', { name: /Bypass permissions/ })).toBeDisabled();
  resolve({ mode: 'bypass_permissions', bypass_available: true });
  await waitFor(() => expect(useChatStore.getState().permissionMode).toBe('bypass_permissions'));
  expect(updateHostPermissionMode).toHaveBeenCalledWith('bypass_permissions');
});

it('shows the mode the execution host reports, also outside Desktop', async () => {
  vi.mocked(getHostPermissionMode).mockResolvedValue({ mode: 'plan_mode', bypass_available: false });
  render(<PermissionModeSelector />);
  expect(await screen.findByRole('button', { name: 'Plan mode' })).toBeInTheDocument();
});

const cycle = () => fireEvent.keyDown(window, { key: 'P', ctrlKey: true, shiftKey: true });

it('shows the localized bypass exceptions without promising to run every tool', async () => {
  const { container } = render(<PermissionModeSelector />);
  fireEvent.click(screen.getByRole('button', { name: 'Ask permissions' }));
  fireEvent.click(screen.getByRole('button', { name: /Bypass permissions/ }));
  expect(screen.queryByText(/all tool calls/i)).not.toBeInTheDocument();
  expect(screen.getByText(/deny.*HTTP.*Browser.*ask/)).toBeInTheDocument();
  // The split-pane divider can intercept clicks inside the composer's stacking context.
  expect(container).not.toContainElement(screen.getByRole('button', { name: 'Cancel' }));
});

it('cycles all six live modes in menu order, confirming bypass before the host request', async () => {
  vi.mocked(updateHostPermissionMode).mockImplementation(async mode => ({ mode, bypass_available: true }));
  await act(async () => { render(<PermissionModeSelector />); });
  for (const mode of ['accept_edits', 'auto', 'plan_mode', 'dont_ask']) {
    await act(async () => { cycle(); });
    expect(updateHostPermissionMode).toHaveBeenLastCalledWith(mode);
    expect(useChatStore.getState().permissionMode).toBe(mode);
  }
  cycle();
  fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
  expect(useChatStore.getState().permissionMode).toBe('dont_ask');
  localStorage.setItem('permission_bypass_confirmed', 'true');
  cycle();
  expect(updateHostPermissionMode).toHaveBeenCalledTimes(4);
  fireEvent.click(screen.getByRole('button', { name: 'Turn on' }));
  await waitFor(() => expect(useChatStore.getState().permissionMode).toBe('bypass_permissions'));
  await act(async () => { cycle(); });
  expect(updateHostPermissionMode).toHaveBeenLastCalledWith('ask_permissions');
  expect(updateHostPermissionMode).toHaveBeenCalledTimes(6);
});

it('ignores repeated shortcuts while pending and keeps the accepted mode on rejection', async () => {
  let reject!: (error: Error) => void;
  vi.mocked(updateHostPermissionMode).mockImplementation(() => new Promise((_, fail) => { reject = fail; }));
  await act(async () => { render(<PermissionModeSelector />); });
  cycle();
  cycle();
  expect(updateHostPermissionMode).toHaveBeenCalledTimes(1);
  expect(localStorage.getItem('permission_mode')).toBe('ask_permissions');
  reject(new Error('Mode rejected'));
  expect(await screen.findByRole('alert')).toHaveTextContent('Mode rejected');
  expect(useChatStore.getState().permissionMode).toBe('ask_permissions');
});
