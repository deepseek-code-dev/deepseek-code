import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import FolderFields from './FolderFields';
import ProjectWorkspaceBar from './ProjectWorkspaceBar';
import TrustProjectDialog from './TrustProjectDialog';
import { getProject, getProjects, type Project } from '../../api';
import { listDirectories } from '../../api/directories';
import { getRemoteFolders, listRemoteDirectories, openRemoteFolder } from '../../api/remoteFolders';
import en from '../../locales/en.json';

vi.mock('../../api/directories', () => ({ listDirectories: vi.fn() }));
vi.mock('../../api/remoteFolders', () => ({ getRemoteFolders: vi.fn(), listRemoteDirectories: vi.fn(), openRemoteFolder: vi.fn() }));
vi.mock('../../api', () => ({ getProject: vi.fn(), getProjects: vi.fn(), updateProject: vi.fn(), createProject: vi.fn(), trustProjectFolders: vi.fn() }));
vi.mock('../../services/bridgeConnection', () => ({ hasNativeDesktop: () => false, hasPhoneEngine: () => false }));

const listing = (path: string, names: string[], parent: string | null = '/home') => ({
  path, parent, home: '/home/dev', roots: ['/'], truncated: 0,
  directories: names.map(name => ({ name, path: `${path}/${name}` })),
});

afterEach(() => vi.resetAllMocks());

describe('folder picker in a browser', () => {
  it('browses server folders and adds the chosen one', async () => {
    vi.mocked(listDirectories).mockImplementation(async path => path === '/home/dev/code'
      ? listing('/home/dev/code', ['app']) : listing('/home/dev', ['code', 'docs']));
    const onChange = vi.fn();
    render(<FolderFields folders={[]} onChange={onChange} />);
    fireEvent.click(screen.getByRole('button', { name: en.projectDialogs.browseFolders }));
    fireEvent.click(await screen.findByRole('option', { name: 'code' }));
    await screen.findByRole('option', { name: 'app' });
    expect(listDirectories).toHaveBeenLastCalledWith('/home/dev/code', false);
    fireEvent.click(screen.getByRole('button', { name: en.folderPicker.select }));
    expect(onChange).toHaveBeenCalledWith(['/home/dev/code']);
    await waitFor(() => expect(screen.queryByRole('listbox')).toBeNull());
  });

  it('opens a typed path, goes up and reports errors readably', async () => {
    vi.mocked(listDirectories).mockImplementation(async path => {
      if (path === '/missing') throw new Error('Folder not found: /missing');
      if (path === '/home') return listing('/home', ['dev'], '/');
      return listing('/home/dev', []);
    });
    render(<FolderFields folders={[]} onChange={vi.fn()} />);
    fireEvent.click(screen.getByRole('button', { name: en.projectDialogs.browseFolders }));
    expect(await screen.findByText(en.folderPicker.empty)).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: en.folderPicker.up }));
    await screen.findByRole('option', { name: 'dev' });
    const inputs = screen.getAllByRole('textbox', { name: en.projectDialogs.folderPath });
    const input = inputs[inputs.length - 1];
    fireEvent.change(input, { target: { value: '/missing' } });
    fireEvent.click(screen.getByRole('button', { name: en.folderPicker.open }));
    expect(await screen.findByText('Folder not found: /missing')).toBeTruthy();
  });
});

describe('folder picker layering', () => {
  it('sits above project dialogs and keeps Escape to itself', async () => {
    vi.mocked(listDirectories).mockResolvedValue(listing('/home/dev', ['code']));
    const outerEscape = vi.fn();
    render(<div onKeyDown={event => { if (event.key === 'Escape') outerEscape(); }}>
      <FolderFields folders={[]} onChange={vi.fn()} />
    </div>);
    fireEvent.click(screen.getByRole('button', { name: en.projectDialogs.browseFolders }));
    const option = await screen.findByRole('option', { name: 'code' });
    const layer = option.closest('[data-modal-layer]')!;
    expect(layer.className).toContain('z-[300]');
    fireEvent.keyDown(option, { key: 'Escape' });
    expect(outerEscape).not.toHaveBeenCalled();
    await waitFor(() => expect(screen.queryByRole('listbox')).toBeNull());
  });
});

describe('remote folder', () => {
  const local = '/data/remote/0123456789abcdef/app';

  it('shows an unknown host key first, then adds the folder chosen on the host', async () => {
    vi.mocked(getRemoteFolders).mockResolvedValue({ hosts: ['box'], folders: {} });
    vi.mocked(listRemoteDirectories).mockImplementation(async (_host, path, _hidden, accept) => {
      if (!path && !accept) return { unknown_key: 'ED25519 SHA256:abc' };
      return path === '/home/dev/app' ? listing('/home/dev/app', []) : listing('/home/dev', ['app']);
    });
    vi.mocked(openRemoteFolder).mockResolvedValue({ path: local, label: 'box:/home/dev/app' });
    const onChange = vi.fn();
    render(<FolderFields folders={[]} onChange={onChange} />);
    fireEvent.click(screen.getByRole('button', { name: en.remoteFolder.add }));
    expect(document.activeElement).toBe(screen.getByLabelText(en.remoteFolder.host));
    fireEvent.change(await screen.findByLabelText(en.remoteFolder.host), { target: { value: 'box' } });
    fireEvent.click(screen.getByRole('button', { name: en.remoteFolder.connect }));
    expect(await screen.findByText('ED25519 SHA256:abc')).toBeTruthy();
    expect(listRemoteDirectories).toHaveBeenLastCalledWith('box', undefined, false, false);
    fireEvent.click(screen.getByRole('button', { name: en.remoteFolder.acceptKey }));
    fireEvent.click(await screen.findByRole('option', { name: 'app' }));
    await screen.findByText(en.folderPicker.empty);
    fireEvent.click(screen.getByRole('button', { name: en.folderPicker.select }));
    await waitFor(() => expect(onChange).toHaveBeenCalledWith([local]));
    expect(openRemoteFolder).toHaveBeenCalledWith('box', '/home/dev/app');
    expect(listDirectories).not.toHaveBeenCalled();
  });

  it('names a saved remote folder by its host and reports a failed login', async () => {
    vi.mocked(getRemoteFolders).mockResolvedValue({ hosts: [], folders: { [local]: 'box:/home/dev/app' } });
    vi.mocked(listRemoteDirectories).mockRejectedValue(new Error('Permission denied'));
    render(<FolderFields folders={[local]} onChange={vi.fn()} />);
    expect(await screen.findByText('box:/home/dev/app')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: en.remoteFolder.add }));
    fireEvent.change(await screen.findByLabelText(en.remoteFolder.host), { target: { value: 'box' } });
    fireEvent.click(screen.getByRole('button', { name: en.remoteFolder.connect }));
    expect(await screen.findByText('Permission denied')).toBeTruthy();
  });

  it('names the host in the trust question and beside the message box', async () => {
    vi.mocked(getRemoteFolders).mockResolvedValue({ hosts: [], folders: { [local]: 'box:/srv/app' } });
    const project = { id: 'p', name: 'app', folders: [{ path: local, trusted: false }] } as unknown as Project;
    const { unmount } = render(<TrustProjectDialog project={project} onTrusted={vi.fn()} onClose={vi.fn()} />);
    expect(await screen.findByText('box:/srv/app')).toBeTruthy();
    expect(screen.queryByText(local)).toBeNull();
    unmount();

    const trusted = { ...project, folders: [{ path: local, trusted: true }] } as unknown as Project;
    vi.mocked(getProjects).mockResolvedValue([trusted]);
    vi.mocked(getProject).mockResolvedValue(trusted);
    render(<ProjectWorkspaceBar projectId="p" onSelect={vi.fn()}><span>branches</span></ProjectWorkspaceBar>);
    expect(await screen.findByText('box')).toBeTruthy();
    expect(screen.queryByText(en.chatChrome.local)).toBeNull();
    expect(screen.getByText('branches').parentElement?.hidden).toBe(true);
  });
});
