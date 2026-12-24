import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import { getProject } from '../../api';
import ConversationWorkspaceBar from './ConversationWorkspaceBar';
import { useUIStore } from '../../stores/useUIStore';
import en from '../../locales/en.json';

const REMOTE = '/data/remote/0123456789abcdef/webapp';
vi.mock('../../api', () => ({ getProject: vi.fn() }));
vi.mock('../../api/remoteFolders', () => ({
  getRemoteFolders: vi.fn(async () => ({ hosts: [], folders: { [REMOTE]: 'devbox:/srv/webapp' } })),
}));
vi.mock('./ProjectWorkspaceBar', () => ({ default: () => null }));
beforeEach(() => useUIStore.getState().setLanguage('en'));

const show = (path: string) => {
  vi.mocked(getProject).mockResolvedValue({ id: 'p', name: 'webapp', workspace_path: path, folders: [{ path, trusted: true }] });
  render(<ConversationWorkspaceBar id="c" projectId="p" data={null} error="" disabled={false} onSelect={vi.fn()} onViewChanges={vi.fn()} onRefresh={vi.fn()} />);
};

it('names the host of a remote project and offers nothing that would open this computer', async () => {
  show(REMOTE);
  expect(await screen.findByText('devbox')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'webapp' }));
  expect(screen.getByRole('menuitem', { name: en.sessionGit.explorer })).toBeDisabled();
  expect(screen.getByRole('menuitem', { name: en.sessionGit.terminal })).toBeDisabled();
  expect(screen.getByRole('menuitem', { name: en.sessionGit.copyPath })).toBeEnabled();
});

it('keeps a local project as it was', async () => {
  show('/srv/webapp');
  fireEvent.click(await screen.findByRole('button', { name: 'webapp' }));
  expect(screen.getByRole('menuitem', { name: en.sessionGit.explorer })).toBeEnabled();
  expect(screen.getByRole('menuitem', { name: en.sessionGit.terminal })).toBeEnabled();
});
