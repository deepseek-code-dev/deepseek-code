import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import { getProject } from '../../api';
import type { RepositoryChanges } from '../../api/git';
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

it('offers branches and pull requests only for a Git repository', async () => {
  vi.mocked(getProject).mockResolvedValue({ id: 'p', name: 'webapp', workspace_path: '/srv/webapp', folders: [{ path: '/srv/webapp', trusted: true }] });
  const bar = (is_repository: boolean) => <ConversationWorkspaceBar id="c" projectId="p" error="" disabled={false} onSelect={vi.fn()} onViewChanges={vi.fn()} onRefresh={vi.fn()}
    data={{ is_repository, branch: is_repository ? 'main' : null, added: 0, removed: 0 } as RepositoryChanges} />;
  const { rerender } = render(bar(false));
  await screen.findByRole('button', { name: 'webapp' });
  expect(screen.queryByRole('button', { name: en.sessionGit.branch })).toBeNull();
  expect(screen.queryByRole('button', { name: en.sessionGit.prOptions })).toBeNull();
  rerender(bar(true));
  expect(screen.getByRole('button', { name: en.sessionGit.branch })).toHaveTextContent('main');
  expect(screen.getByRole('button', { name: en.sessionGit.prOptions })).toBeInTheDocument();
});

it('keeps a local project as it was', async () => {
  show('/srv/webapp');
  fireEvent.click(await screen.findByRole('button', { name: 'webapp' }));
  expect(screen.getByRole('menuitem', { name: en.sessionGit.explorer })).toBeEnabled();
  expect(screen.getByRole('menuitem', { name: en.sessionGit.terminal })).toBeEnabled();
});
