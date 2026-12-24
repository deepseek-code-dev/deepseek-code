import React from 'react';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import AppTitleBar, { WindowFrame } from './AppTitleBar';

const native = vi.hoisted(() => ({
  minimize: vi.fn(), toggleMaximize: vi.fn(), close: vi.fn(), startDragging: vi.fn(),
  isMaximized: vi.fn(), onResized: vi.fn(),
}));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => native }));

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal('__TAURI_INTERNALS__', {});
  vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue('Windows NT 10.0');
  native.minimize.mockResolvedValue(undefined);
  native.toggleMaximize.mockResolvedValue(undefined);
  native.close.mockResolvedValue(undefined);
  native.startDragging.mockResolvedValue(undefined);
  native.isMaximized.mockResolvedValue(false);
  native.onResized.mockResolvedValue(vi.fn());
});
afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

describe('AppTitleBar', () => {
  it('keeps toolbar actions outside the drag region and invokes native controls', async () => {
    const action = vi.fn();
    const { container } = render(<AppTitleBar><button onClick={action}>Menu</button></AppTitleBar>);
    fireEvent.click(screen.getByRole('button', { name: 'Menu' }));
    expect(action).toHaveBeenCalledOnce();
    expect(screen.getByText('Menu').closest('[data-tauri-drag-region]')).toBeNull();
    expect(container.querySelector('[data-tauri-drag-region]')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Minimize' }));
    fireEvent.click(screen.getByRole('button', { name: 'Maximize' }));
    fireEvent.click(screen.getByRole('button', { name: 'Close window' }));
    expect(native.minimize).toHaveBeenCalledOnce();
    expect(native.toggleMaximize).toHaveBeenCalledOnce();
    expect(native.close).toHaveBeenCalledOnce();
    await waitFor(() => expect(native.onResized).toHaveBeenCalledOnce());
  });

  it('updates restore state after native resizing and releases the listener', async () => {
    const stop = vi.fn();
    native.onResized.mockResolvedValue(stop);
    const { unmount } = render(<AppTitleBar />);
    await waitFor(() => expect(native.onResized).toHaveBeenCalledOnce());
    native.isMaximized.mockResolvedValue(true);
    await act(async () => { await native.onResized.mock.calls[0][0](); });
    expect(screen.getByRole('button', { name: 'Restore' })).toBeInTheDocument();
    unmount();
    expect(stop).toHaveBeenCalledOnce();
  });

  it('releases a listener that resolves after unmount', async () => {
    let resolve!: (stop: () => void) => void;
    native.onResized.mockReturnValue(new Promise(done => { resolve = done; }));
    const { unmount } = render(<AppTitleBar />);
    unmount();
    const stop = vi.fn();
    await act(async () => { resolve(stop); });
    expect(stop).toHaveBeenCalledOnce();
  });

  it('draws the controls on Linux, which has no system title bar', async () => {
    vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue('Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15');
    render(<AppTitleBar />);
    fireEvent.click(screen.getByRole('button', { name: 'Close window' }));
    expect(native.close).toHaveBeenCalledOnce();
    await waitFor(() => expect(native.onResized).toHaveBeenCalledOnce());
  });

  it('moves the window on Linux only once the mouse moves, so a double click can maximize it', () => {
    vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue('X11; Linux x86_64');
    const { container } = render(<AppTitleBar />);
    const region = container.querySelector('[data-tauri-drag-region]')!;
    const tauri = vi.fn();
    document.addEventListener('mousedown', tauri);
    fireEvent.mouseDown(region, { button: 0, clientX: 10, clientY: 10 });
    fireEvent.mouseMove(region, { buttons: 1, clientX: 12, clientY: 10 });
    fireEvent.mouseUp(region);
    fireEvent.mouseMove(region, { buttons: 0, clientX: 40, clientY: 10 });
    expect(native.startDragging).not.toHaveBeenCalled();
    fireEvent.doubleClick(region);
    expect(native.toggleMaximize).toHaveBeenCalledOnce();
    fireEvent.mouseDown(region, { button: 0, clientX: 10, clientY: 10 });
    fireEvent.mouseMove(region, { buttons: 1, clientX: 20, clientY: 10 });
    fireEvent.mouseMove(region, { buttons: 1, clientX: 30, clientY: 10 });
    expect(native.startDragging).toHaveBeenCalledOnce();
    expect(tauri).not.toHaveBeenCalled();
    document.removeEventListener('mousedown', tauri);
  });

  it('leaves Android alone', () => {
    vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue('Mozilla/5.0 (Linux; Android 15)');
    render(<AppTitleBar />);
    expect(screen.queryByRole('group', { name: 'Window controls' })).not.toBeInTheDocument();
  });

  it.each(['browser', 'macOS'])('does not add window controls in %s', (platform) => {
    if (platform === 'browser') vi.stubGlobal('__TAURI_INTERNALS__', undefined);
    else vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue('Macintosh');
    const { container } = render(<AppTitleBar><button>Menu</button></AppTitleBar>);
    expect(screen.getByText('Menu')).toBeInTheDocument();
    expect(screen.queryByRole('group', { name: 'Window controls' })).not.toBeInTheDocument();
    expect(!!container.querySelector('[data-tauri-drag-region]')).toBe(platform === 'macOS');
    expect(screen.getByText('Menu').closest('[data-tauri-drag-region]')).toBeNull();
    expect(native.onResized).not.toHaveBeenCalled();
  });

  it('uses the workspace header instead of stacking a second toolbar on macOS', () => {
    vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue('Macintosh');
    const { container } = render(<AppTitleBar workspace={<button>Session</button>} trailing={<button>Panel</button>} />);
    const bar = container.querySelector('[data-app-titlebar]')!;
    expect([...bar.children].map(child => child.textContent)).toEqual(['Session', 'Panel']);
    expect(bar).not.toHaveClass('border-b');
  });

  it('places trailing actions after the drag region and before window controls', async () => {
    const { container } = render(<AppTitleBar trailing={<button>Panel</button>}><button>Menu</button></AppTitleBar>);
    const panel = screen.getByRole('button', { name: 'Panel' });
    const dragRegion = container.querySelector('[data-tauri-drag-region]')!;
    expect(panel.closest('[data-tauri-drag-region]')).toBeNull();
    expect(dragRegion.compareDocumentPosition(panel) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(panel.compareDocumentPosition(screen.getByRole('group', { name: 'Window controls' })) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    await waitFor(() => expect(native.onResized).toHaveBeenCalledOnce());
  });

  it('provides controls on screens without a toolbar', async () => {
    render(<WindowFrame><div>Login</div></WindowFrame>);
    expect(screen.getByText('Login')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Close window' })).toBeInTheDocument();
    await waitFor(() => expect(native.onResized).toHaveBeenCalledOnce());
  });
});
