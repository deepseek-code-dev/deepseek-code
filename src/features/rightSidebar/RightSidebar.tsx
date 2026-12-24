import SubagentPanel from './SubagentPanel';
import React, { useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { Maximize2, Minimize2, Plus, Terminal, X } from 'lucide-react';
import { WindowDragRegion } from '../../components/AppTitleBar';
import { useI18n } from '../../hooks/useI18n';
import { RIGHT_SIDEBAR_TABS, useRightSidebarStore } from '../../stores/useRightSidebarStore';
import { useUIStore } from '../../stores/useUIStore';
import type { WorkspaceScope } from '../../api/workspaceFiles';
import TerminalPanel, { type TerminalPanelHandle } from '../../components/TerminalPanel';
import RightSidebarFilesTab from './RightSidebarFilesTab';
import RightSidebarBrowserTab from './RightSidebarBrowserTab';
import { useCurrentWorkspaceScope, useWorkspaceRoots } from './files/useWorkspaceScope';

export const RIGHT_SIDEBAR_ID = 'right-sidebar';

function terminalTitle(cwd: string | undefined, id: string, fallback: string) {
  // A private chat workspace has a generated directory, not a project name.
  const folder = cwd?.split(/[/\\]/).filter(Boolean).pop();
  const label = folder && !/^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$/i.test(folder) ? folder : fallback;
  // A shell on an SSH host says so: both computers may have the same prompt.
  const host = cwd?.match(/^(?:[^/\\]*@)?([^/\\:@]{2,}):\//)?.[1];
  if (host) return id === 'terminal' ? `${host}: ${folder}` : `${host}: ${folder} ${id.split(':')[1]}`;
  return id === 'terminal' ? label : `${label} ${id.split(':')[1]}`;
}

const WorkspaceTerminal = React.forwardRef<TerminalPanelHandle, { scope: WorkspaceScope; active: boolean; onClose: () => void; onReady: (cwd: string) => void }>(({ scope, active, onClose, onReady }, ref) => {
  const { t } = useI18n();
  const workspace = useWorkspaceRoots(scope);
  const [folder, setFolder] = useState<{ cwd?: string } | null>(null);
  useEffect(() => {
    if (!folder && !workspace.loading && !workspace.error) setFolder({ cwd: workspace.roots[0]?.path });
  }, [folder, workspace.loading, workspace.error, workspace.roots]);
  if (folder) return <TerminalPanel ref={ref} active={active} cwd={folder.cwd} onClose={onClose} onWorkspaceSession={session => onReady(session.cwd)} />;
  if (workspace.error) return <p role="alert" className="p-4 text-xs text-danger">{workspace.error}</p>;
  return <p role="status" className="p-4 text-xs">{t('rightSidebar.resolvingTerminal')}</p>;
});

export default function RightSidebar({ onClose, active, tabHost, fullView, onToggleFullView }: {
  onClose: () => void;
  active: boolean;
  tabHost: HTMLDivElement | null;
  fullView: boolean;
  onToggleFullView: () => void;
}) {
  const { t } = useI18n();
  const { tab, tabs: allTabs, setTab, openTab, addTerminal, closeTab } = useRightSidebarStore();
  const subprocess = useUIStore(s => s.subprocess);
  // A terminal needs a program. Its tab is hidden rather than closed: the engine may allow it after a restart.
  const tabs = useMemo(() => subprocess ? allTabs : allTabs.filter(item => item.kind !== 'terminal'), [allTabs, subprocess]);
  const addable = RIGHT_SIDEBAR_TABS.filter(id => subprocess || id !== 'terminal');
  const terminals = useRef(new Map<string, TerminalPanelHandle>());
  const [shells, setShells] = useState<Record<string, { scope: WorkspaceScope; cwd?: string }>>({});
  const tabRefs = useRef(new Map<string, HTMLButtonElement>());
  const [adding, setAdding] = useState(false);
  const [closing, setClosing] = useState(false);
  const [error, setError] = useState('');
  const scope = useCurrentWorkspaceScope();
  const terminalSelected = tabs.some(item => item.kind === 'terminal' && item.id === tab);
  // Opening Files or restoring the sidebar must not start a shell. Bind the folder on first selection.
  useEffect(() => {
    if (active && terminalSelected && !shells[tab]) setShells(current => ({ ...current, [tab]: { scope } }));
  }, [active, terminalSelected, tab, scope, shells]);
  useEffect(() => {
    if (!active) { setAdding(false); return; }
    tabRefs.current.get(tab)?.parentElement?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
  }, [active, tab, tabHost, shells[tab]?.cwd, fullView]);
  const hasFiles = tabs.some(item => item.kind === 'file' || item.kind === 'files');
  const fileActive = tab === 'files' || tabs.some(item => item.kind === 'file' && item.id === tab);
  const close = async (id: string) => {
    if (closing) return;
    const terminal = terminals.current.get(id);
    if (terminal) {
      setClosing(true); setError('');
      try { if (!await terminal.requestClose()) return; }
      catch (error) { setError(error instanceof Error ? error.message : String(error)); return; }
      finally { setClosing(false); }
    }
    if (shells[id]) setShells(current => { const next = { ...current }; delete next[id]; return next; });
    closeTab(id);
  };
  const keyboard = (event: React.KeyboardEvent, id: string) => {
    const index = tabs.findIndex(item => item.id === id);
    if (event.key === 'Delete') { event.preventDefault(); void close(id); return; }
    const next = event.key === 'ArrowRight' ? (index + 1) % tabs.length : event.key === 'ArrowLeft' ? (index + tabs.length - 1) % tabs.length : event.key === 'Home' ? 0 : event.key === 'End' ? tabs.length - 1 : null;
    if (next === null) return;
    event.preventDefault(); setTab(tabs[next].id); tabRefs.current.get(tabs[next].id)?.focus();
  };
  const fullViewLabel = t(fullView ? 'rightSidebar.exitFullView' : 'rightSidebar.enterFullView');
  const ViewIcon = fullView ? Minimize2 : Maximize2;
  const header = (
    <div className="relative flex h-11 shrink-0 items-center gap-1 pl-2 text-deepseek-text">
      <div role="tablist" aria-label={t('rightSidebar.tabs')} className="flex min-w-0 items-center gap-1 overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
        {tabs.map(item => {
          const selected = item.id === tab;
          const cwd = shells[item.id]?.cwd;
          const title = item.kind === 'subagent' ? (item.invocation.description || 'Subagent')
            : item.kind === 'file' ? item.relativePath
            : item.kind === 'terminal' ? terminalTitle(cwd, item.id, t('chatChrome.terminal'))
            : t(`rightSidebar.${item.kind}`);
          const duplicate = item.kind === 'file' && tabs.some(other => other.kind === 'file' && other.id !== item.id && other.name === item.name);
          return <div key={item.id} className={`flex shrink-0 items-center rounded-md ${selected ? 'bg-deepseek-btn-hover text-deepseek-text' : 'text-deepseek-textSecondary'}`}>
            <button type="button" role="tab" ref={node => { if (node) tabRefs.current.set(item.id, node); else tabRefs.current.delete(item.id); }}
              id={`${RIGHT_SIDEBAR_ID}-tab-${item.id}`} aria-controls={`${RIGHT_SIDEBAR_ID}-content`} aria-selected={selected} tabIndex={selected ? 0 : -1}
              title={item.kind === 'file' ? item.path : cwd || title} onClick={() => setTab(item.id)} onKeyDown={event => keyboard(event, item.id)}
              className="max-w-[190px] truncate rounded-md px-2 py-1.5 text-xs hover:bg-deepseek-hover focus-visible:ring-2 focus-visible:ring-blue-500">
              {item.kind === 'terminal' && <Terminal size={14} aria-hidden="true" className="mr-1 inline-block align-[-2px]" />}
              {item.kind === 'file' ? (duplicate ? `${item.rootId}/${item.relativePath}` : item.name) : title}
            </button>
            <button type="button" aria-label={t('rightSidebar.closeTab', { title })} title={t('rightSidebar.closeTab', { title })} disabled={closing} onClick={() => void close(item.id)} className="mr-1 rounded p-0.5 hover:bg-deepseek-hover"><X size={12} /></button>
          </div>;
        })}
      </div>
      <div className="relative shrink-0" onBlur={event => { if (!event.currentTarget.contains(event.relatedTarget)) setAdding(false); }}
        onKeyDown={event => { if (adding && event.key === 'Escape') { event.stopPropagation(); setAdding(false); } }}>
        <button type="button" title={t('rightSidebar.openTab')} aria-label={t('rightSidebar.openTab')} aria-expanded={adding} onClick={() => setAdding(value => !value)} className="rounded p-1 text-deepseek-textSecondary hover:bg-deepseek-hover"><Plus size={16} /></button>
        {adding && <div className="absolute right-0 top-full z-30 rounded-lg border border-deepseek-border bg-deepseek-bg p-1 shadow-lg">
          {addable.map(id => <button key={id} type="button" className="block w-full rounded px-4 py-2 text-left text-xs hover:bg-deepseek-hover" onClick={() => {
            if (id === 'terminal' && Object.keys(shells).length) addTerminal();
            else openTab(id);
            setAdding(false);
          }}>{id === 'terminal' ? t('chatChrome.terminal') : t(`rightSidebar.${id}`)}</button>)}
        </div>}
      </div>
      <WindowDragRegion />
      {tabHost ? <button type="button" title={fullViewLabel} aria-label={fullViewLabel} onClick={onToggleFullView} className="shrink-0 rounded-md p-1.5 text-deepseek-textSecondary hover:bg-deepseek-hover"><ViewIcon size={15} /></button>
        : <button type="button" title={t('rightSidebar.close')} aria-label={t('rightSidebar.close')} onClick={onClose} className="mr-2 rounded p-1 text-deepseek-textSecondary hover:bg-deepseek-hover"><X size={16} /></button>}
    </div>
  );
  return <aside id={RIGHT_SIDEBAR_ID} aria-label={t('rightSidebar.panel')} className="flex h-full w-full min-w-0 flex-col bg-deepseek-bg">
    {active && (tabHost ? createPortal(header, tabHost) : header)}
    {error && <p role="alert" className="px-3 text-xs text-red-600">{error}</p>}
    <div role="tabpanel" id={`${RIGHT_SIDEBAR_ID}-content`} aria-labelledby={tab ? `${RIGHT_SIDEBAR_ID}-tab-${tab}` : undefined} className="min-h-0 flex-1 overflow-hidden">
      {!tabs.length && <div className="flex h-full items-center justify-center gap-2">{addable.map(id => <button type="button" key={id} onClick={() => { openTab(id); }} className="rounded-md bg-deepseek-hover px-3 py-2 text-xs">{id === 'terminal' ? t('chatChrome.terminal') : t(`rightSidebar.${id}`)}</button>)}</div>}
      {tabs.map(item => item.kind === 'subagent' && <div key={item.id} hidden={tab !== item.id} className="h-full"><SubagentPanel invocation={item.invocation} active={active && tab === item.id} /></div>)}
      {hasFiles && <div hidden={!fileActive} className="h-full"><RightSidebarFilesTab /></div>}
      {tabs.some(item => item.kind === 'browser') && <div hidden={tab !== 'browser'} className="h-full"><RightSidebarBrowserTab /></div>}
      {tabs.map(item => item.kind === 'terminal' && shells[item.id] && <div key={item.id} hidden={tab !== item.id} className="h-full">
        <WorkspaceTerminal ref={handle => { if (handle) terminals.current.set(item.id, handle); else terminals.current.delete(item.id); }}
          scope={shells[item.id].scope} active={active && tab === item.id} onClose={() => void close(item.id)}
          onReady={cwd => setShells(current => ({ ...current, [item.id]: { ...current[item.id], cwd } }))} />
      </div>)}
    </div>
  </aside>;
}
