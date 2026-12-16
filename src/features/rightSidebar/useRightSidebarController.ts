import type { SubagentInvocation } from '../../api/subagents';
import { useCallback, useEffect, useRef, useState } from 'react';
import { clampRightSidebarWidth, useRightSidebarStore } from '../../stores/useRightSidebarStore';
import { normalizeBrowserUrl } from './browser/browserUrl';

/** Window event that asks for a panel; chat links send `{ panel: 'browser', url }`. */
export const OPEN_PANEL_EVENT = 'request-open-panel';

export function openSubagentPanel(invocation: SubagentInvocation) {
  window.dispatchEvent(new CustomEvent(OPEN_PANEL_EVENT, { detail: { panel: 'subagent', invocation } }));
}

/** Ctrl+Alt+B (Cmd+Option+B on macOS). Matching `key` leaves AltGr layouts that type a character alone. */
export function isRightSidebarShortcut(event: KeyboardEvent): boolean {
  return (event.ctrlKey || event.metaKey) && event.altKey && !event.shiftKey && event.key.toLowerCase() === 'b';
}

export function useRightSidebarController({ allowed, otherPanelOpen, closeOtherPanels, pathname, narrowScreen }: {
  /** Whether the current route shows the sidebar (chat views only). */
  allowed: boolean;
  /** A document preview or the artifacts list currently owns the right-panel slot. */
  otherPanelOpen: boolean;
  closeOtherPanels: () => void;
  pathname: string;
  narrowScreen: boolean;
}) {
  const open = useRightSidebarStore(s => s.open);
  const setOpen = useRightSidebarStore(s => s.setOpen);
  const storedWidth = useRightSidebarStore(s => s.width);
  const visible = allowed && open && !otherPanelOpen;
  const [expanded, setExpanded] = useState(false);
  const fullView = visible && !narrowScreen && expanded;
  const [viewportWidth, setViewportWidth] = useState(() => window.innerWidth);
  useEffect(() => {
    if (!visible) return;
    const resize = () => setViewportWidth(window.innerWidth);
    resize();
    window.addEventListener('resize', resize);
    return () => window.removeEventListener('resize', resize);
  }, [visible]);
  useEffect(() => { setExpanded(false); }, [pathname, visible, narrowScreen]);
  useEffect(() => {
    if (!fullView) return;
    const exit = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented) return;
      if (event.target instanceof Element && event.target.closest('.xterm, [role="dialog"], [role="menu"]')) return;
      setExpanded(false);
    };
    window.addEventListener('keydown', exit);
    return () => window.removeEventListener('keydown', exit);
  }, [fullView]);

  // One right panel at a time. A document preview or the artifacts list takes the
  // slot while it is shown and the sidebar's `open` preference is kept, so closing
  // them brings the sidebar back. Explicitly showing the sidebar dismisses them.
  const toggle = useCallback(() => {
    if (visible) {
      setOpen(false);
      return;
    }
    if (otherPanelOpen) closeOtherPanels();
    setOpen(true);
  }, [visible, otherPanelOpen, closeOtherPanels, setOpen]);

  const toggleRef = useRef(toggle);
  toggleRef.current = toggle;
  useEffect(() => {
    if (!allowed) return;
    const handler = (event: KeyboardEvent) => {
      if (!isRightSidebarShortcut(event)) return;
      event.preventDefault();
      toggleRef.current();
    };
    window.addEventListener('keydown', handler);
    return () => window.removeEventListener('keydown', handler);
  }, [allowed]);

  // Chat links ("Open chat links in: In-App Sidebar") and the left Tools > Browser
  // entry open the Browser tab. The request is honoured on any route; the sidebar
  // shows once a chat view is active.
  const otherPanelRef = useRef({ otherPanelOpen, closeOtherPanels });
  otherPanelRef.current = { otherPanelOpen, closeOtherPanels };
  useEffect(() => {
    const handler = (event: Event) => {
      const detail = (event as CustomEvent<{ panel?: string; url?: unknown; invocation?: SubagentInvocation } | undefined>).detail;
      if (detail?.panel === 'subagent' && detail.invocation?.child_session_id && detail.invocation.parent_session_id) {
        if (otherPanelRef.current.otherPanelOpen) otherPanelRef.current.closeOtherPanels();
        useRightSidebarStore.getState().openSubagent(detail.invocation);
        return;
      }
      if (detail?.panel === 'terminal' || detail?.panel === 'files') {
        if (otherPanelRef.current.otherPanelOpen) otherPanelRef.current.closeOtherPanels();
        useRightSidebarStore.getState().openTab(detail.panel);
        return;
      }
      if (detail?.panel !== 'browser') return;
      let url: string | undefined;
      if (typeof detail.url === 'string') {
        const result = normalizeBrowserUrl(detail.url);
        if (!result.ok) return;
        url = result.url;
      }
      if (otherPanelRef.current.otherPanelOpen) otherPanelRef.current.closeOtherPanels();
      useRightSidebarStore.getState().openBrowser(url);
    };
    window.addEventListener(OPEN_PANEL_EVENT, handler);
    return () => window.removeEventListener(OPEN_PANEL_EVENT, handler);
  }, []);

  const close = useCallback(() => setOpen(false), [setOpen]);
  const width = clampRightSidebarWidth(storedWidth, viewportWidth);
  return { visible, toggle, close, width, fullView, toggleFullView: () => setExpanded(value => !value) };
}
