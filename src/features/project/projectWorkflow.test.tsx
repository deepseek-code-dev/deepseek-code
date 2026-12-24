import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import CreateProjectDialog from './CreateProjectDialog';
import ProjectWorkspaceBar from './ProjectWorkspaceBar';
import { createProject, getProject, getProjects, trustProjectFolders, updateProject } from '../../api';
import EditProjectDialog from './EditProjectDialog';
import { useUIStore } from '../../stores/useUIStore';
import { useWorkspaceModeStore } from '../../stores/useWorkspaceModeStore';

const connection = vi.hoisted(() => ({ mode: 'desktop' }));
vi.mock('../../services/bridgeConnection', async importOriginal => ({
  ...await importOriginal<typeof import('../../services/bridgeConnection')>(),
  hasNativeDesktop: () => connection.mode === 'desktop', hasPhoneEngine: () => connection.mode === 'local',
}));
vi.mock('../../api', () => ({
  createProject: vi.fn(), getProject: vi.fn(), getProjects: vi.fn(),
  trustProjectFolders: vi.fn(), updateProject: vi.fn(),
}));

const project = {
  id: 'project-1', name: 'Example', description: '', instructions: '', workspace_path: 'C:\\work\\first',
  folders: [{ path: 'C:\\work\\first', trusted: false }], is_archived: 0, created_at: '', updated_at: '',
};

beforeEach(() => {
  vi.resetAllMocks();
  connection.mode = 'desktop';
  useUIStore.setState({ subprocess: true });
  useWorkspaceModeStore.setState({ mode: 'chat', lastCodeProjectId: null });
  vi.mocked(getProjects).mockResolvedValue([project]);
  vi.mocked(getProject).mockResolvedValue(project);
});

describe('project creation and trust', () => {
  it.each(['web', 'local'])('asks for a name only in %s mode and skips the trust question', async mode => {
    connection.mode = mode;
    const onCreated = vi.fn();
    const onClose = vi.fn();
    const own = { ...project, folders: [{ path: '/data/projects/Notes', trusted: true }] };
    vi.mocked(createProject).mockResolvedValue(own);
    render(<CreateProjectDialog onCreated={onCreated} onClose={onClose} />);
    expect(screen.queryByLabelText('Folder path')).not.toBeInTheDocument();
    const submit = screen.getByRole('button', { name: 'Create project' });
    expect(submit).toBeDisabled();
    fireEvent.change(screen.getByLabelText('Project name'), { target: { value: 'Notes' } });
    fireEvent.click(submit);
    await waitFor(() => expect(onClose).toHaveBeenCalledOnce());
    expect(createProject).toHaveBeenCalledWith('Notes', '', []);
    expect(onCreated).toHaveBeenCalledWith(own);
    expect(screen.queryByText('Trust this folder?')).not.toBeInTheDocument();
  });

  it('offers SSH folders only where the engine can start ssh', () => {
    const { unmount } = render(<CreateProjectDialog onCreated={vi.fn()} onClose={vi.fn()} />);
    expect(screen.getByRole('button', { name: /SSH/ })).toBeInTheDocument();
    unmount();
    useUIStore.setState({ subprocess: false });
    render(<CreateProjectDialog onCreated={vi.fn()} onClose={vi.fn()} />);
    expect(screen.queryByRole('button', { name: /SSH/ })).not.toBeInTheDocument();
  });

  it('has no folder controls where the phone runs the engine', async () => {
    connection.mode = 'local';
    render(<EditProjectDialog project={project} onClose={vi.fn()} onRemove={vi.fn()} />);
    expect(screen.queryByRole('button', { name: 'Add folder' })).not.toBeInTheDocument();
    render(<ProjectWorkspaceBar projectId={project.id} onSelect={vi.fn()} />);
    await screen.findByRole('button', { name: `Remove folder ${project.workspace_path}` });
    expect(screen.queryByRole('button', { name: 'Add project folders' })).not.toBeInTheDocument();
  });

  it('requires a folder, preserves an explicit name, and does not trust on cancel', async () => {
    const onCreated = vi.fn();
    const onClose = vi.fn();
    vi.mocked(createProject).mockResolvedValue(project);
    render(<CreateProjectDialog onCreated={onCreated} onClose={onClose} />);
    const submit = screen.getByRole('button', { name: 'Create project' });
    expect(submit).toBeDisabled();
    fireEvent.change(screen.getByLabelText('Project name'), { target: { value: 'Example' } });
    expect(submit).toBeDisabled();
    fireEvent.change(screen.getByLabelText('Folder path'), { target: { value: 'C:\\work\\first' } });
    fireEvent.click(screen.getByRole('button', { name: 'Add' }));
    fireEvent.click(submit);
    await screen.findByText('Trust this folder?');
    expect(createProject).toHaveBeenCalledWith('Example', '', ['C:\\work\\first']);
    expect(trustProjectFolders).not.toHaveBeenCalled();
    expect(onCreated).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(onClose).toHaveBeenCalledOnce();
    expect(trustProjectFolders).not.toHaveBeenCalled();
  });

  it.each([
    ['C:\\work\\项目目录', '', '项目目录'],
    ['C:\\work\\first\\', '   ', 'first'],
    ['/home/work/example/', '', 'example'],
    ['\\\\server\\share\\folder\\', '', 'folder'],
    ['C:\\work\\first', '  Custom name  ', 'Custom name'],
  ])('creates from %s with name %j as %s', async (path, name, expected) => {
    vi.mocked(createProject).mockResolvedValue(project);
    render(<CreateProjectDialog onCreated={vi.fn()} onClose={vi.fn()} />);
    fireEvent.change(screen.getByLabelText('Project name'), { target: { value: name } });
    fireEvent.change(screen.getByLabelText('Folder path'), { target: { value: path } });
    fireEvent.click(screen.getByRole('button', { name: 'Add' }));
    const submit = screen.getByRole('button', { name: 'Create project' });
    expect(submit).toBeEnabled();
    fireEvent.click(submit);
    await screen.findByText('Trust this folder?');
    expect(createProject).toHaveBeenCalledWith(expected, '', [path]);
  });

  it('uses the first remaining folder when several folders are selected', async () => {
    vi.mocked(createProject).mockResolvedValue(project);
    render(<CreateProjectDialog onCreated={vi.fn()} onClose={vi.fn()} />);
    for (const path of ['C:\\work\\first', 'C:\\work\\second']) {
      fireEvent.change(screen.getByLabelText('Folder path'), { target: { value: path } });
      fireEvent.click(screen.getByRole('button', { name: 'Add' }));
    }
    expect(screen.getByLabelText('Project name')).toHaveAttribute('placeholder', 'first');
    fireEvent.click(screen.getByRole('button', { name: 'Remove C:\\work\\first' }));
    expect(screen.getByLabelText('Project name')).toHaveAttribute('placeholder', 'second');
    fireEvent.click(screen.getByRole('button', { name: 'Create project' }));
    await screen.findByText('Trust this folder?');
    expect(createProject).toHaveBeenCalledWith('second', '', ['C:\\work\\second']);
  });

  it('selects the project only after explicit trust succeeds', async () => {
    const onCreated = vi.fn();
    const trusted = { ...project, folders: [{ ...project.folders[0], trusted: true }] };
    vi.mocked(createProject).mockResolvedValue(project);
    vi.mocked(trustProjectFolders).mockResolvedValue(trusted);
    render(<CreateProjectDialog onCreated={onCreated} onClose={vi.fn()} />);
    fireEvent.change(screen.getByLabelText('Project name'), { target: { value: 'Example' } });
    fireEvent.change(screen.getByLabelText('Folder path'), { target: { value: project.workspace_path } });
    fireEvent.click(screen.getByRole('button', { name: 'Add' }));
    fireEvent.click(screen.getByRole('button', { name: 'Create project' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Trust folder' }));
    await waitFor(() => expect(onCreated).toHaveBeenCalledWith(trusted));
  });
});

describe('chat project folders', () => {
  it('remembers the displayed Code project for the next new chat', async () => {
    useWorkspaceModeStore.getState().setMode('code');
    render(<ProjectWorkspaceBar projectId={project.id} onSelect={vi.fn()} />);
    await waitFor(() => expect(useWorkspaceModeStore.getState().lastCodeProjectId).toBe(project.id));
  });

  it('prevents removing the last folder', async () => {
    render(<ProjectWorkspaceBar projectId={project.id} onSelect={vi.fn()} />);
    expect(await screen.findByRole('button', { name: `Remove folder ${project.workspace_path}` })).toBeDisabled();
    expect(updateProject).not.toHaveBeenCalled();
  });

  it('saves an added directory and requests consent without implicitly trusting it', async () => {
    const trusted = { ...project, folders: [{ ...project.folders[0], trusted: true }] };
    vi.mocked(getProject).mockResolvedValue(trusted);
    const updated = { ...trusted, folders: [...trusted.folders, { path: 'C:\\work\\second', trusted: false }] };
    vi.mocked(updateProject).mockResolvedValue(updated);
    render(<ProjectWorkspaceBar projectId={project.id} onSelect={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Add project folders' }));
    fireEvent.change(screen.getByLabelText('Folder path'), { target: { value: 'C:\\work\\second' } });
    fireEvent.click(screen.getByRole('button', { name: 'Add' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save folders' }));
    await screen.findByText('Trust this folder?');
    expect(updateProject).toHaveBeenCalledWith(project.id, { folders: [project.workspace_path, 'C:\\work\\second'] });
    expect(trustProjectFolders).not.toHaveBeenCalled();
  });
});
