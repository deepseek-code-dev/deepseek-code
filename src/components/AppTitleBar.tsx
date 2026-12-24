import React, { useEffect, useRef, useState } from 'react';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { Minus, Square, Copy, X } from 'lucide-react';
import { useI18n } from '../hooks/useI18n';

// Windows and Linux use a frameless window (tauri.windows.conf.json, tauri.linux.conf.json).
export const hasCustomTitleBar = () =>
  typeof window !== 'undefined' && !!(window as any).__TAURI_INTERNALS__ &&
  /Windows|Linux/i.test(navigator.userAgent) && !/Android/i.test(navigator.userAgent);

export const hasMacTitleBar = () =>
  typeof window !== 'undefined' && !!(window as any).__TAURI_INTERNALS__ &&
  /Macintosh/i.test(navigator.userAgent);

const DRAG_DISTANCE = 4;

export function WindowDragRegion() {
  const pressed = useRef<{ x: number; y: number } | null>(null);
  // Tauri moves the window from the first press on. On Linux the window manager
  // then takes the mouse and a double click never arrives, so there the move
  // starts with the first real movement.
  const linux = hasCustomTitleBar() && /Linux/i.test(navigator.userAgent);
  const call = (action: 'startDragging' | 'toggleMaximize') => {
    void getCurrentWindow()[action]().catch(error => console.error(`Window ${action} failed:`, error));
  };
  const handlers = linux ? {
    onMouseDown: (event: React.MouseEvent) => {
      event.stopPropagation(); // Keeps Tauri's own handler out.
      pressed.current = event.button === 0 ? { x: event.clientX, y: event.clientY } : null;
    },
    onMouseMove: (event: React.MouseEvent) => {
      const from = pressed.current;
      if (!from) return;
      if (!(event.buttons & 1)) { pressed.current = null; return; }
      if (Math.hypot(event.clientX - from.x, event.clientY - from.y) < DRAG_DISTANCE) return;
      pressed.current = null;
      call('startDragging');
    },
    onMouseUp: () => { pressed.current = null; },
    onDoubleClick: () => call('toggleMaximize'),
  } : {};
  return <div data-tauri-drag-region={hasCustomTitleBar() || hasMacTitleBar() || undefined} {...handlers} className="min-w-4 flex-1 self-stretch" />;
}

export default function AppTitleBar({ children, workspace, trailing }: {
  children?: React.ReactNode;
  workspace?: React.ReactNode;
  /** Controls placed at the right edge, before the window controls and outside the drag region. */
  trailing?: React.ReactNode;
}) {
  const custom = hasCustomTitleBar();
  const { t } = useI18n();
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    if (!custom) return;
    const appWindow = getCurrentWindow();
    let disposed = false;
    let unlisten: (() => void) | undefined;
    const update = async () => {
      try {
        const value = await appWindow.isMaximized();
        if (!disposed) setMaximized(value);
      } catch (error) {
        console.error('Failed to read window state:', error);
      }
    };
    void update();
    void appWindow.onResized(update).then(stop => {
      if (disposed) stop();
      else unlisten = stop;
    }).catch(error => console.error('Failed to watch window state:', error));
    return () => { disposed = true; unlisten?.(); };
  }, [custom]);

  const run = (action: 'minimize' | 'toggleMaximize' | 'close') => {
    void getCurrentWindow()[action]().catch(error => {
      console.error(`Window ${action} failed:`, error);
    });
  };

  return (
    <div dir="ltr" data-app-titlebar className="relative z-40 flex min-h-11 shrink-0 items-start select-none md:items-center">
      {children}
      {workspace ?? <WindowDragRegion />}
      {trailing}
      {custom && (
        <div className="flex h-11 shrink-0 text-deepseek-text" role="group" aria-label={t('windowControls.group')}>
          <button type="button" aria-label={t('windowControls.minimize')} title={t('windowControls.minimize')} onClick={() => run('minimize')} className="w-[46px] flex items-center justify-center hover:bg-black/5 dark:hover:bg-white/10"><Minus size={15} strokeWidth={1.5} /></button>
          <button type="button" aria-label={t(maximized ? 'windowControls.restore' : 'windowControls.maximize')} title={t(maximized ? 'windowControls.restore' : 'windowControls.maximize')} onClick={() => run('toggleMaximize')} className="w-[46px] flex items-center justify-center hover:bg-black/5 dark:hover:bg-white/10">
            {maximized ? <Copy size={13} strokeWidth={1.5} /> : <Square size={13} strokeWidth={1.5} />}
          </button>
          <button type="button" aria-label={t('windowControls.close')} title={t('windowControls.close')} onClick={() => run('close')} className="w-[46px] flex items-center justify-center hover:bg-[#c42b1c] hover:text-white"><X size={17} strokeWidth={1.5} /></button>
        </div>
      )}
    </div>
  );
}

// Keep controls available on screens without the main toolbar. The transformed
// content area contains fixed dialog surfaces below the title bar.
export function WindowFrame({ children }: { children: React.ReactNode }) {
  if (!hasCustomTitleBar() && !hasMacTitleBar()) return <>{children}</>;
  return (
    <div className="flex h-screen flex-col overflow-hidden bg-deepseek-bg">
      <AppTitleBar />
      <div className="min-h-0 flex-1 overflow-auto [transform:translateZ(0)] [&>*]:!min-h-full [&>*]:!h-full">{children}</div>
    </div>
  );
}
