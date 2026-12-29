import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { Link, MemoryRouter, Route, Routes } from 'react-router-dom';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import App from '../App';
import MainContent from './MainContent';
import ModelSelector from './ModelSelector';
import VoiceInput from './VoiceInput';
import { getConversation, getGenerationStatus, getProject, getStreamStatus, updateHostPermissionMode } from '../api';
import { newChatPermission } from '../stores/newChatPermission';
import { useGeneralSettingsStore } from '../stores/useGeneralSettingsStore';
import { useWorkspaceModeStore } from '../stores/useWorkspaceModeStore';
import { useProjectStore } from '../stores/useProjectStore';
import { useUIStore } from '../stores/useUIStore';
import en from '../locales/en.json';

vi.mock('../api', async importOriginal => {
  const actual = await importOriginal<Record<string, unknown>>();
  // Pending promises keep background requests from resolving into unrelated UI state.
  return Object.fromEntries(Object.entries(actual).map(([name, value]) => [name, typeof value === 'function' ? vi.fn(() => new Promise(() => {})) : value]));
});

beforeEach(() => {
  localStorage.clear();
  useUIStore.getState().setLanguage('en');
  useWorkspaceModeStore.getState().setMode('chat');
});

describe('home and composer controls with the English interface', () => {
  it('keeps the mode of a new chat in the composer until the chat is created', async () => {
    useWorkspaceModeStore.getState().setMode('code');
    useGeneralSettingsStore.setState({ defaultPermissionMode: 'accept_edits' });
    try {
      render(<MemoryRouter><MainContent onNewChat={vi.fn()} /></MemoryRouter>);
      await screen.findByRole('button', { name: en.permissionMode.accept_edits });
      fireEvent.keyDown(window, { key: 'P', ctrlKey: true, shiftKey: true });
      await screen.findByRole('button', { name: en.permissionMode.auto });
      expect(updateHostPermissionMode).not.toHaveBeenCalled();
      expect(newChatPermission(true)).toEqual({ permission_mode: 'auto' });
      // A chat made from the sidebar does not take over what the box shows.
      expect(newChatPermission(false)).toEqual({ permission_mode: 'accept_edits' });
    } finally {
      useGeneralSettingsStore.setState({ defaultPermissionMode: 'auto' });
      useWorkspaceModeStore.getState().setMode('chat');
    }
  });

  it('lets a phone send a message although it has no Git to ask about branches', async () => {
    useWorkspaceModeStore.getState().setMode('code');
    useProjectStore.getState().setPendingProjectId('p1');
    try {
      render(<MemoryRouter><MainContent onNewChat={vi.fn()} /></MemoryRouter>);
      fireEvent.change(document.querySelector('textarea')!, { target: { value: 'Hello' } });
      // With Git the branches have to arrive first.
      expect(screen.getByRole('button', { name: en.chat.send })).toBeDisabled();
      act(() => useUIStore.getState().setSubprocess(false));
      expect(screen.getByRole('button', { name: en.chat.send })).toBeEnabled();
    } finally {
      act(() => useUIStore.getState().setSubprocess(true));
      useProjectStore.getState().setPendingProjectId(null);
      useWorkspaceModeStore.getState().setMode('chat');
    }
  });

  it('opens English help from the account menu alongside Usage', async ({ onTestFinished }) => {
    vi.stubGlobal('__APP_VERSION__', 'test');
    onTestFinished(() => { vi.unstubAllGlobals(); });
    window.location.hash = '#/';
    render(<App />);
    fireEvent.click(await screen.findByRole('button', { name: /\bUser\b/ }));
    expect(screen.getByRole('menuitem', { name: en.shell.usage })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('menuitem', { name: en.sidebar.getHelp }));
    expect(screen.getByRole('dialog', { name: en.sidebar.supportTitle })).toBeInTheDocument();
  });

  it('names the model selector and its empty placeholder in English', () => {
    render(<ModelSelector models={[]} currentModelString="" onModelChange={vi.fn()} />);
    const button = screen.getByRole('button', { name: en.models.modelAndEffort });
    expect(button).toHaveTextContent(en.models.selectModel);
  });

  it('names the landing composer actions even when Send is disabled', () => {
    render(<MemoryRouter><MainContent onNewChat={vi.fn()} /></MemoryRouter>);
    expect(screen.getByRole('button', { name: en.chatsPage.more })).toHaveAttribute('aria-expanded', 'false');
    expect(screen.getByRole('button', { name: en.chat.send })).toHaveAttribute('aria-label', en.chat.send);
  });

  it('previews a starter task in the focused composer without sending it', () => {
    useWorkspaceModeStore.getState().setMode('code');
    const onNewChat = vi.fn();
    render(<MemoryRouter><MainContent onNewChat={onNewChat} /></MemoryRouter>);
    fireEvent.click(screen.getByRole('button', { name: /Explain this codebase/ }));
    expect(screen.getByRole('textbox')).toHaveFocus();
    expect((screen.getByRole('textbox') as HTMLTextAreaElement).value).toContain('overview of this codebase');
    expect(onNewChat).not.toHaveBeenCalled();
  });

  it('keeps keyboard focus in the replacement composer after the first Enter', async () => {
    Element.prototype.scrollTo = vi.fn();
    render(<MemoryRouter><MainContent onNewChat={vi.fn()} /></MemoryRouter>);
    const landing = document.querySelector('textarea')!;
    landing.focus();
    fireEvent.change(landing, { target: { value: 'First question' } });
    fireEvent.keyDown(landing, { key: 'Enter' });
    await screen.findByText('First question');
    expect(landing).not.toBeInTheDocument();
    expect(document.querySelector('textarea')).toHaveFocus();
  });

  it('greets with the project name in a chat without messages, never while it loads', async () => {
    Element.prototype.scrollTo = vi.fn();
    vi.mocked(getStreamStatus).mockResolvedValue({ active: false, eventCount: 0 });
    vi.mocked(getGenerationStatus).mockResolvedValue({ active: false } as never);
    let finish!: () => void;
    vi.mocked(getConversation).mockImplementation(id => new Promise(resolve => {
      finish = () => resolve({ id, title: 'New Chat', workspace_mode: 'code', project_id: 'p1', messages: id === 'full' ? [{ id: 'u1', role: 'user', content: 'Earlier question' }] : [] } as never);
    }));
    vi.mocked(getProject).mockResolvedValue({ id: 'p1', name: 'webapp' } as never);
    const greeting = en.home.projectGreeting.replace('{project}', 'webapp');
    render(<MemoryRouter initialEntries={['/chat/empty']}>
      <Link to="/chat/full">Full</Link>
      <Routes><Route path="/chat/:id" element={<MainContent onNewChat={vi.fn()} />} /></Routes>
    </MemoryRouter>);
    try {
      expect(screen.queryByRole('heading', { level: 1 })).not.toBeInTheDocument();
      await waitFor(() => expect(getConversation).toHaveBeenCalled());
      finish();
      expect(await screen.findByRole('heading', { name: greeting })).toBeInTheDocument();
      fireEvent.click(screen.getByRole('region', { name: en.home.suggestions }).querySelector('button')!);
      expect(document.querySelector('textarea')!.value).not.toBe('');
      fireEvent.click(screen.getByText('Full'));
      await waitFor(() => expect(getConversation).toHaveBeenCalledWith('full'));
      finish();
      await screen.findByText('Earlier question');
      expect(screen.queryByRole('heading', { name: greeting })).not.toBeInTheDocument();
    } finally {
      vi.mocked(getProject).mockImplementation(() => new Promise(() => {}));
      useWorkspaceModeStore.getState().setMode('chat');
    }
  });

  it('names the Stop generation button while a response is streaming', async () => {
    Element.prototype.scrollTo = vi.fn();
    vi.mocked(getStreamStatus).mockResolvedValue({ active: true, eventCount: 0 });
    render(<MemoryRouter initialEntries={['/chat/conversation-1']}>
      <Routes><Route path="/chat/:id" element={<MainContent onNewChat={vi.fn()} />} /></Routes>
    </MemoryRouter>);
    const stop = await screen.findByRole('button', { name: en.chat.stopGenerating });
    expect(stop).toHaveAttribute('title', en.chat.stopGenerating);
  });

  it('restores the title and project when reopening a buffered conversation', async () => {
    Element.prototype.scrollTo = vi.fn();
    vi.mocked(getStreamStatus).mockResolvedValueOnce({ active: true, eventCount: 0 })
      .mockResolvedValue({ active: false, eventCount: 0 });
    vi.mocked(getConversation).mockImplementation(async id => ({
      id, title: `Session ${id}`, project_id: `project-${id}`, messages: [],
    } as never));
    const onTitleChange = vi.fn();
    render(<MemoryRouter initialEntries={['/chat/first']}>
      <Link to="/chat/first">First</Link><Link to="/chat/second">Second</Link>
      <Routes><Route path="/chat/:id" element={<MainContent onNewChat={vi.fn()} onTitleChange={onTitleChange} />} /></Routes>
    </MemoryRouter>);
    await screen.findByRole('button', { name: en.chat.stopGenerating });
    fireEvent.click(screen.getByText('Second'));
    await waitFor(() => expect(onTitleChange).toHaveBeenLastCalledWith('Session second'));
    fireEvent.click(screen.getByText('First'));
    await waitFor(() => expect(onTitleChange).toHaveBeenLastCalledWith('Session first'));
    expect(useProjectStore.getState().currentProjectId).toBe('project-first');
  });

  it('names the voice input dialog and close button in English', () => {
    render(<VoiceInput isOpen onResult={vi.fn()} onClose={vi.fn()} />);
    expect(screen.getByRole('dialog', { name: en.chat.voiceInput })).toBeInTheDocument();
    expect(screen.getByRole('heading', { name: en.chat.voiceInput })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: en.chat.closeVoiceInput })).toBeInTheDocument();
  });

  it('keeps earlier answers and the draft when sending fails before the message is shown', async () => {
    Element.prototype.scrollTo = vi.fn();
    vi.mocked(getStreamStatus).mockResolvedValue({ active: false, eventCount: 0 });
    vi.mocked(getConversation).mockResolvedValue({
      id: 'conversation-1', title: 'Chat', model: 'm', project_id: 'project-1', messages: [
        { id: 'u1', role: 'user', content: 'Earlier question' },
        { id: 'a1', role: 'assistant', content: 'Earlier answer' },
      ],
    } as never);
    vi.mocked(getProject).mockRejectedValue(new TypeError('Failed to fetch'));
    useProjectStore.getState().setCurrentProjectId('project-1');
    render(<MemoryRouter initialEntries={['/chat/conversation-1']}>
      <Routes><Route path="/chat/:id" element={<MainContent onNewChat={vi.fn()} />} /></Routes>
    </MemoryRouter>);
    expect(await screen.findByText('Earlier answer')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: en.chatsPage.more })).toHaveAttribute('aria-expanded', 'false');
    expect(screen.getByRole('button', { name: en.chat.send })).toHaveAttribute('aria-label', en.chat.send);
    const composer = document.querySelector('textarea')!;
    fireEvent.change(composer, { target: { value: 'New question' } });
    fireEvent.keyDown(composer, { key: 'Enter' });
    await waitFor(() => expect(screen.getAllByRole('alert').some(alert => alert.textContent === en.network.unreachable)).toBe(true));
    await waitFor(() => expect(getProject).toHaveBeenCalled());
    expect(screen.getByText('Earlier answer')).toBeInTheDocument();
    expect(composer).toHaveValue('New question');
  });
});
