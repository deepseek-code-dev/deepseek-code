import { fireEvent, render, screen } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import SidebarNavigation from './SidebarNavigation';
import { useGeneralSettingsStore } from '../stores/useGeneralSettingsStore';
import { useUIStore } from '../stores/useUIStore';
import en from '../locales/en.json';

const native = vi.hoisted(() => ({ desktop: true }));
vi.mock('../services/bridgeConnection', async original => ({
  ...await original<typeof import('../services/bridgeConnection')>(),
  hasNativeDesktop: () => native.desktop,
}));

beforeEach(() => {
  native.desktop = true;
  useUIStore.setState({ subprocess: true });
  useUIStore.getState().setLanguage('en');
  useGeneralSettingsStore.setState({ showCodingView: true });
});

describe('sidebar tools', () => {
  it.each([false, true])('keeps workspace actions in the sidebar and setup pages out of Tools (collapsed=%s)', collapsed => {
    const panel = vi.fn();
    render(<MemoryRouter><SidebarNavigation collapsed={collapsed} onNewChat={vi.fn()} onSearch={vi.fn()} onPanel={panel} onNavigate={vi.fn()} onSwarm={vi.fn()} /></MemoryRouter>);
    const tools = screen.getByRole('button', { name: 'Tools' });
    expect(screen.getByRole('navigation')).toContainElement(tools);
    expect(screen.queryByRole('button', { name: en.sidebar.extensions })).toBeNull();
    fireEvent.click(tools);
    for (const name of [en.sidebar.computerUse, en.sidebar.imIntegration, en.sidebar.customize, en.sidebar.h5Access]) {
      expect(screen.queryByRole('menuitem', { name })).toBeNull();
    }
    fireEvent.click(screen.getByRole('menuitem', { name: 'GitHub' }));
    expect(panel).toHaveBeenCalledWith('github');
    fireEvent.click(tools);
    fireEvent.click(screen.getByRole('menuitem', { name: en.shell.agentWorktree }));
    expect(panel).toHaveBeenCalledWith('worktrees');
    expect(tools).toHaveAttribute('aria-expanded', 'false');
  });
  it('leaves out the tools a phone cannot run', () => {
    native.desktop = false;
    useUIStore.setState({ subprocess: false });
    render(<MemoryRouter><SidebarNavigation collapsed={false} onNewChat={vi.fn()} onSearch={vi.fn()} onPanel={vi.fn()} onNavigate={vi.fn()} onSwarm={vi.fn()} /></MemoryRouter>);
    fireEvent.click(screen.getByRole('button', { name: 'Tools' }));
    for (const name of [en.sidebar.terminal, 'GitHub', en.shell.agentWorktree, en.sidebar.appStudio]) {
      expect(screen.queryByRole('menuitem', { name })).toBeNull();
    }
    for (const name of [en.sidebar.browser, en.sidebar.code, en.sidebar.memory, en.sidebar.knowledge]) {
      expect(screen.getByRole('menuitem', { name })).toBeInTheDocument();
    }
  });
  it('hides both agent entries when Coding View is disabled', () => {
    useGeneralSettingsStore.setState({ showCodingView: false });
    render(<MemoryRouter><SidebarNavigation collapsed={false} onNewChat={vi.fn()} onSearch={vi.fn()} onPanel={vi.fn()} onNavigate={vi.fn()} onSwarm={vi.fn()} /></MemoryRouter>);
    fireEvent.click(screen.getByRole('button', { name: 'Tools' }));
    expect(screen.queryByRole('menuitem', { name: en.sidebar.agent })).toBeNull();
    expect(screen.queryByRole('menuitem', { name: en.shell.agentWorktree })).toBeNull();
  });
  it('keeps tools available with a collapsed sidebar and supports keyboard menu navigation', () => {
    const panel = vi.fn();
    render(<MemoryRouter><SidebarNavigation collapsed onNewChat={vi.fn()} onSearch={vi.fn()} onPanel={panel} onNavigate={vi.fn()} onSwarm={vi.fn()} /></MemoryRouter>);
    const trigger = screen.getByRole('button', { name: 'Tools' });
    fireEvent.click(trigger);
    const terminal = screen.getByRole('menuitem', { name: en.sidebar.terminal });
    expect(terminal).toHaveFocus();
    fireEvent.keyDown(terminal, { key: 'End' });
    expect(screen.getByRole('menuitem', { name: en.sidebar.appStudio })).toHaveFocus();
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
    expect(trigger).toHaveFocus();
    fireEvent.click(trigger);
    fireEvent.click(screen.getByRole('menuitem', { name: en.sidebar.terminal }));
    expect(panel).toHaveBeenCalledWith('terminal');
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
    fireEvent.click(trigger);
    fireEvent.focusIn(screen.getByRole('button', { name: en.sidebar.newChat }));
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
  });
});
